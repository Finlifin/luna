# `newtype` and `typealias`

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/user-defined-types/newtype-and-typealias.md)

## Introduction

Flurry provides two distinct declarations for introducing a named type backed by an existing type:

- **`typealias`** introduces a **transparent alias** for an existing type (or type computation). It adds no new nominal type identity—the alias and its target denote the exact same type everywhere.
- **`newtype`** introduces a **distinct nominal type** with its own type identity while preserving a direct representation relationship with its underlying type. Inspired by Haskell's zero-cost `newtype` abstraction boundary, it prevents semantically distinct values that share the same physical representation (such as `UserId` vs. `OrderId`, or meters vs. seconds) from being accidentally mixed, without paying any runtime wrapper overhead.

Choose **`newtype`** whenever two concepts sharing an encoding must be separated by the type system; choose **`typealias`** whenever you want a readable name for an existing type or parameterized type computation without creating a nominal barrier.

## Syntax

```text
typealias_def -> typealias id (<parameter*>)? = expr
newtype_def -> newtype id (<parameter*>)? = pub? expr
as_expr -> expr.as(expr)
```

Parameter lists (supporting `Type` parameters, comptime value parameters, trait constraints, and optional defaults `.name: T = default`) and right-hand type expressions follow the global Flurry grammar.

## Formal Specification

### `typealias` Semantics

1. **Zero nominal identity**: A `typealias` creates no new type identity. Anywhere an alias is referenced, it resolves transparently to the type produced by its right-hand expression.
2. **Parameterized alias targets**: For a parameterized `typealias Name<params...> = target_expr`, the target type's identity follows the normal evaluation and identity rules of `target_expr` (for instance, `typealias Pair<T> = Tuple<T, T>` resolves to `Tuple<T, T>`, not a new nominal `Pair` head).
3. **Pure factory caching unchanged**: Repeated invocations of pure comptime type factories retain their standard memoization and result-reuse semantics; naming a factory application through a `typealias` does not alter caching or normal-form head preservation.

### `newtype` Semantics

1. **Independent nominal identity**: Every `newtype` declaration defines a fresh nominal type identity distinct from its underlying type and distinct from every other `newtype` declaration (even one wrapping the same underlying type).
2. **Direct representation preservation**: A `newtype` preserves the exact physical size, alignment, and valid value encoding of its underlying type. This guarantee applies strictly along the declared direct representation edge—it **never** generalizes into permission to cast between arbitrary same-size types.
3. **Complete interface isolation (no inheritance)**: A `newtype` does **not** automatically inherit any of its underlying type's:
   - Struct fields or enum variants;
   - Constructors;
   - Inherent methods;
   - Trait implementations (including scalar/numeric traits, `Copy`, `Clone`, or custom traits).
   Any methods, traits, or resource operations desired on the `newtype` must be declared or derived explicitly on the `newtype` itself and follow their own contracts.

### Representation Visibility and Resource Safety

Access to the direct representation conversion (`value.as(Newtype)` to wrap and `wrapped.as(Underlying)` to unwrap) is governed by module visibility and resource traits:

| `newtype` Declaration / Trait | Inside Defining Module & Submodules | Outside Defining Module |
|---|---|---|
| `newtype Name = Underlying` (default private repr) | Direct `.as(Name)` / `.as(Underlying)` allowed | Direct `.as(...)` wrap/unwrap **rejected**; external code uses public constructors/methods |
| `newtype Name = pub Underlying` (public repr) | Direct `.as(Name)` / `.as(Underlying)` allowed | Transparent strong-type `.as(Name)` / `.as(Underlying)` conversion allowed |
| `newtype` implementing `Linear` | Direct `.as(...)` wrap/unwrap allowed inside defining module only | **Rejected** even with `pub`; external modules must construct and consume via public APIs |
| `newtype` implementing `Drop` | Safe `g.as(Underlying)` **forbidden** from silently bypassing `Drop.drop` | Safe `g.as(Underlying)` **forbidden** from silently bypassing `Drop.drop` |

Summary of the resource invariants:

- **Default encapsulation**: By default, the representation edge is private to the defining module and its submodules so a module can enforce domain invariants (e.g., non-empty, sorted, validated IDs) in its constructors.
- **Opt-in transparent representation (`= pub Underlying`)**: Use `newtype Name = pub Underlying` when you want strong nominal separation *plus* open cross-module explicit conversion via `.as(...)`.
- **`Linear` protection**: A `Linear` newtype's linear consumption discipline cannot be bypassed from outside its defining module via `.as(...)`.
- **`Drop` protection**: In safe code, unwrapping a `Drop`-implementing newtype via `g.as(Underlying)` is forbidden because extracting the inner representation would silently skip `Drop.drop`.

#### Worked Module Visibility, `Linear`, and `Drop` Boundaries

The following sketch contrasts default encapsulated `newtype`, transparent `= pub Underlying`, and resource-bearing `newtype` declarations:

```flurry
-- 1. Default private representation: only this module and submodules may use .as(...)
pub newtype ValidatedPort = u16;

pub fn make_port(raw: u16) -> ?ValidatedPort {
    if raw == 0u16 {
        null
    } else {
        raw.as(ValidatedPort)
    }
}

pub fn port_number(port: ValidatedPort) -> u16 {
    port.as(u16)
}

-- 2. Transparent strong-type representation: external modules may explicitly wrap/unwrap
--    via .as(Millimeters) and .as(u32), while still preventing accidental mixing with Seconds.
pub newtype Millimeters = pub u32;
pub newtype Seconds = pub u32;
```

In an external module importing these declarations:

```flurry
-- Valid: Millimeters uses `= pub u32`
let length = 250u32.as(Millimeters);
let raw_mm = length.as(u32);

-- Rejected: Millimeters and Seconds remain distinct nominal types despite `= pub u32`
let bad_time: Seconds = length;

-- Rejected: ValidatedPort has private representation; external code must call make_port(...)
let bypassed = 0u16.as(ValidatedPort);
```

And when a `newtype` carries a `Drop` destructor (such as a file descriptor or guard token):

```flurry
newtype GuardToken = u32;

impl Drop for GuardToken {
    fn drop(*self) {
        -- Release external resource cleanly without moving out of *self
        println("releasing guard token");
    }
}

fn rejected_drop_bypass(token: GuardToken) -> u32 {
    -- Rejected in safe code: cannot silently unwrap a Drop newtype and skip Drop.drop
    token.as(u32)
}
```

By preventing safe `.as(Underlying)` on `Drop` newtypes and blocking external `.as(...)` on `Linear` newtypes, Flurry guarantees that zero-cost representation wrapping can never be abused to leak resources or forge linear proofs.

### Comparison Matrix: `typealias` vs. `newtype` vs. Single-Field `struct`

| Dimension | `typealias A = T` | `newtype N = T` | `struct S { value: T }` |
|---|---|---|---|
| **Type identity** | Identical to `T` (`A == T`) | Distinct nominal type (`N != T`) | Distinct nominal type (`S != T`) |
| **Layout / size / alignment** | Identical to `T` | Guaranteed identical to `T` | Compiler-managed struct layout |
| **Inherits methods & traits of `T`** | Yes (transparent) | **No** | **No** |
| **Conversion syntax** | None needed (same type) | Explicit `.as(N)` / `.as(T)` along direct edge | Construction `S { value: x }` and field access `s.value` |
| **Cross-module conversion** | Transparent | Private by default; opt-in via `= pub T` | Controlled by field visibility (`pub value: T`) |
| **Generic parameter syntax** | `typealias A<...> = ...` | `newtype N<...> = ...` | `struct S where ... { ... }` |

## Core Examples

### Nominal Separation (`newtype`) vs. Transparent Naming (`typealias`)

Store both user identifiers and order identifiers as `u32`, while statically preventing callers from mixing them up:

```flurry
typealias Count = u32;
newtype UserId = u32;
newtype OrderId = u32;

fn show_user(id: UserId) {
    println("user {}", id.as(u32));
}

fn show_order(id: OrderId) {
    println("order {}", id.as(u32));
}

test {
    let count: Count = 42;
    let user = count.as(UserId);
    let order = count.as(OrderId);

    show_user(user);
    show_order(order);
}
```

Output:

```text
user 42
order 42
```

Both `show_user` and `show_order` explicitly unwrap their parameter back to `u32` inside the defining module before formatting. Notice also that `count: Count` is interchangeable with `u32` because `Count` is a transparent `typealias`, whereas `user` and `order` are distinct nominal types and are moved when passed to `show_user` / `show_order`.

The following calls are **statically rejected**:

```flurry
test {
    -- Rejected: OrderId has a distinct nominal identity from UserId
    let order = 42u32.as(OrderId);
    show_user(order);
}

test {
    -- Rejected: Count is transparent for u32, not UserId
    let count: Count = 42;
    show_user(count);
}
```

Neither `Count` (no new identity, equal to `u32`) nor `OrderId` (its own distinct nominal identity) can satisfy a `UserId` parameter merely because all three share a 32-bit representation.

### No Automatic Member or Method Inheritance

Wrapping a `struct` in a `newtype` isolates its methods and fields completely:

```flurry
struct Point {
    x: i32,
    y: i32,

    fn horizontal(self) -> i32 {
        self.x
    }
}

newtype ScreenPoint = Point;

test {
    let screen = (Point { x: 12, y: 8 }).as(ScreenPoint);
    println("x: {}", screen.as(Point).horizontal());
}
```

Output: `x: 12`.

Calling `screen.as(Point).horizontal()` succeeds because it explicitly unwraps `ScreenPoint` to `Point` first. Writing `screen.horizontal()` directly is a compile-time error—a `newtype` declaration never grants direct access to the underlying type's methods or fields.

## Nested Representation Types Inside Containers

### Referencing Outer Type Parameters and `Self`

A `typealias` or `newtype` nested inside a generic container (`struct`, `enum`, etc.) may reference enclosing generic parameters or `Self`. Each instantiation of the enclosing container produces its own distinct member identity—nested types from different outer instantiations are never collapsed into a single parameterless declaration:

```flurry
struct Holder where T {
    value: T,

    typealias Payload = T;
    newtype Wrapped = Payload;

    fn get(self) -> T {
        let wrapped = self.value.as(Wrapped);
        wrapped.as(Payload)
    }
}

fn run() -> bool {
    Holder<bool> { value: true }.get()
}
```

Although `Wrapped` declares no explicit `<...>` parameter list of its own (so callers inside `Holder` do not repeat `T`), the compiler's internal nominal identity for `Wrapped` captures the enclosing `Holder<T>` environment for representation instantiation and type equality. If the underlying representation were written `newtype Wrapped = Self;`, `Self` would refer to the full `Holder<T>` instance, and each `.as(...)` step would still traverse exactly one direct representation edge.

### Projecting Public Nested Types From Parameterized Containers

Public nested `typealias` and `newtype` members can be projected from outside the container, supplying outer container arguments and member arguments separately:

```flurry
struct Tagged where Context {
    pub typealias Payload = Context;
    pub newtype Wrapped<T> = T;
}

fn accept(value: Tagged<bool>.Payload) -> Tagged<bool>.Wrapped<bool> {
    value.as(Tagged<bool>.Wrapped<bool>)
}

fn run() -> bool {
    accept(true).as(bool)
}
```

Key identity and visibility boundaries:

- `Tagged<bool>.Wrapped<bool>` and `Tagged<char>.Wrapped<bool>` are **distinct types**, even though both have underlying representation `bool`, because their captured outer container environments (`Context = bool` vs. `Context = char`) differ.
- Accessibility of nested type members is still enforced strictly by visibility (`pub`, package, private)—supplying explicit outer/member arguments never bypasses module encapsulation.

### Transparent Container Aliases Preserve Members and Environments

A `typealias` pointing to a parameterized container preserves all of that container's members and its captured instance environment without re-declaring anything:

```flurry
typealias FlagTag = Tagged<bool>;

fn preserve(value: FlagTag.Wrapped<bool>) -> Tagged<bool>.Wrapped<bool> {
    value
}
```

`FlagTag.Wrapped<bool>` and `Tagged<bool>.Wrapped<bool>` are identical types. The alias neither re-declares `Wrapped` nor escalates visibility of private members, and any member default arguments are still interpreted in `Tagged<bool>`'s environment.

### Chaining Parameterized Aliases and Multi-Hop Projections

Aliases can forward computed `Type` values into containers and chain projections across multiple layers:

```flurry
typealias Tag<Context> = Tagged<Context>;

comptime fn WrappedType(context: Type, value: Type) -> Type {
    Tag<context>.Wrapped<value>
}

struct Catalog where Context {
    pub typealias Selected = Tagged<Context>;
}

comptime fn SelectedType(context: Type, value: Type) -> Type {
    Catalog<context>.Selected.Wrapped<value>
}
```

At every hop in a chained projection:

1. Each projection resolves inside the concrete container environment selected by the preceding layer.
2. Unfolding a transparent alias never re-executes the function call that produced the outer `Type`.
3. Well-formedness checks on the outer container and alias are never skipped: the outer layer must succeed **before** the next layer's member arguments are evaluated.

Trace of `SelectedType(bool, char)`:

```text
Step 1: Construct and validate Catalog<bool>   (outer environment: Context = bool)
Step 2: Project .Selected in Catalog<bool>     -> resolves transparent alias to Tagged<bool>
Step 3: Project .Wrapped<char> in Tagged<bool> -> evaluates `char` in caller scope,
                                                  constructs Tagged<bool>.Wrapped<char>
```

Notice that `Catalog<bool>.Selected` does not re-construct `Catalog<bool>` when `.Wrapped<char>` is projected, and if `Catalog<Context>` had a violated formation constraint (such as a missing trait bound), step 1 fails before `.Wrapped<value>`'s argument `value` is ever evaluated.

### Projecting Members From Computed Function-Call Types

When a type position begins with a `comptime` function call, the call completes first to produce a concrete `Type` value, and member lookup then resolves on that returned container:

```flurry
comptime fn SelectTag(flag: bool) -> Type {
    if flag { Tagged<bool> } else { Tagged<char> }
}

fn character(value: SelectTag(false).Payload) -> char {
    value
}
```

Important boundary with normal-form heads:

- Member projection on `SelectTag(false)` works because `SelectTag` executes to a concrete `Type` (`Tagged<char>`), using `Tagged<char>`'s identity and original access permissions.
- This is **not** equivalent to unfolding a normal-form head (`pure comptime fn Id<T> -> Type { T }`): even when a normal-form function's body returns `Tagged<T>`, the preserved normal-form head `Id<T>` cannot be unfolded to look up `Tagged<T>`'s members.

Local `const` bindings to factory functions preserve their comptime-callable category in type positions:

```flurry
fn preserve_flag(value: bool) -> bool {
    const Factory = SelectTag;
    let preserved: Factory(true).Payload = value;
    preserved
}
```

### Evaluation Order and Lexical Scope Split in Dynamic Member Construction

Outer and member `Type` arguments can both come from runtime-of-comptime (`comptime fn`) computations:

```flurry
comptime fn Wrapped(context: Type, value: Type) -> Type {
    Tagged<context>.Wrapped<value>
}
```

Dynamic nested nominal construction follows strict ordering and scoping rules:

1. **Outer before inner**: Evaluate and check `Tagged<context>` completely before evaluating `Wrapped`'s arguments. If outer checking fails or an outer argument performs an early `return`, member arguments are **never** evaluated.
2. **Single evaluation & defaults**: At each layer, explicit arguments are evaluated **once each in source order**, followed by omitted default parameters in **declaration order** (where later defaults may reference already-evaluated earlier inputs).
3. **Deferred dynamic well-formedness**: Nominal construction retains its formation obligations (such as trait bounds on dynamic `Type` parameters) and verifies them once concrete `Type` values are known, emitting the constructed `Type` only after all checks pass.
4. **Caller vs. container lexical scope**:
   - **Explicit member arguments** are resolved in the **caller's lexical environment**;
   - **Member defaults and the member body** are resolved in the **selected container's environment**.
   For example, inside `Tagged<T>`, writing `Tagged<bool>.Wrapped<T>` binds the explicit argument `T` to the caller's `T`—never substituting the selected container's `bool`. Inside the member definition itself, `Self` always denotes the already-constructed and checked outer container type.

#### Worked Lexical Scope Split Example

```flurry
struct Outer where T {
    pub newtype Member<U, .SameAsOuter: Type = T> = Tuple<U, SameAsOuter>;

    fn project_with_caller_t(x: Tuple<T, bool>) -> Outer<bool>.Member<T> {
        -- Explicit argument `T` resolves in the caller's scope (Outer<T>'s T).
        -- Omitted default `.SameAsOuter` resolves in the selected container's scope (Outer<bool>'s T = bool).
        -- Therefore Outer<bool>.Member<T> has underlying representation Tuple<T, bool>.
        x.as(Outer<bool>.Member<T>)
    }
}
```

| Expression Position in `Outer<bool>.Member<T>` | Resolution Scope | Bound Value (inside `Outer<char>`) |
|---|---|---|
| Outer argument `bool` | Caller scope | `bool` |
| Explicit member argument `T` | **Caller scope** | `char` |
| Omitted member default `.SameAsOuter = T` | **Selected container scope (`Outer<bool>`)** | `bool` |
| `Self` inside `Member`'s definition | **Selected container scope** | `Outer<bool>` |

### Outer Value Parameters Governing Member Parameter Types

An outer container's comptime value parameter can determine the **type** of a nested `newtype`'s own value parameter:

```flurry
struct Config where enabled: bool { flag: bool }

struct Holder where enabled: bool {
    pub newtype Wrapped<config: Config<enabled>> = bool;
}

comptime fn Build() -> Type {
    Holder<true>.Wrapped<Config<true> { flag: true }>
}
```

Here, selecting `Holder<true>` fixes the member parameter `config`'s domain to `Config<true>`. Passing `Config<false> { flag: true }` is **rejected**, even though `Config<true>` and `Config<false>` have identical field types. If the outer `bool` argument comes from a `comptime` call, that call executes exactly once, and its resulting value determines `config`'s required type—the caller's own local `enabled` variable is never confused with the selected outer instance's parameter.

### Complete Struct Values as `newtype` Parameters Read Inside Inherent `impl`

A `newtype` may take complete composite comptime values (such as structs) as parameters and read them inside inherent `impl` methods:

```flurry
struct Settings { enabled: bool }
newtype Packet<settings: Settings> = bool;

impl Packet<settings> where settings: Settings {
    fn read(self) -> bool { self.as(bool) and settings.enabled }
}

fn run() -> bool {
    true.as(Packet<Settings { enabled: true }>).read()
}
```

When `read()` is called, `settings` is deduced directly from the receiver's nominal type identity (`Packet<Settings { enabled: true }>`). Both candidate matching and final evidence checking validate the declared layout and field types of `Settings`; the method body reads the concrete instance parameter without re-evaluating the constructor expression.

#### Inherited Preconditions at Definition Site

Nested definitions inherit their enclosing container's declared type preconditions. However, definition-site well-formedness still applies strictly: a caller happening to pass a type that satisfies an extra constraint never excuses a generic nested definition that omitted a required precondition on its own signature.

```flurry
trait Keyed {}
impl Keyed for u32 {}

struct Table where K :- Keyed {
    -- Valid: nested member inherits K :- Keyed from Table
    pub newtype Entry = K;
}

struct OpenBox where T {
    -- Rejected at definition site: T is not constrained by Keyed on OpenBox or on BadAlias,
    -- even if some caller later instantiates OpenBox<u32>.
    pub typealias BadAlias = Table<T>.Entry;
}
```

## Dynamic Well-Formedness Checking of Transparent Aliases

Parameter constraints (`where` / trait bounds) on a transparent `typealias` are enforced even when arguments arrive dynamically during `comptime` evaluation:

```flurry
trait Allowed {}
impl Allowed for bool {}

typealias Accepted<T :- Allowed> = T;

comptime fn AcceptedType(value: Type) -> Type {
    Accepted<value>
}
```

Trace of `AcceptedType`:

- `AcceptedType(bool)` proves `bool :- Allowed`, unfolds the alias body, and returns plain `bool` with zero extra nominal identity.
- `AcceptedType(char)` fails during `comptime` invocation **before** unfolding the alias body because no `Allowed` evidence exists for `char`.
- Explicit arguments and defaults are evaluated once each, and **all** declared formation conditions are verified prior to expanding the alias body. Even if the alias body never mentions a constrained parameter (e.g., `typealias Guarded<T :- Allowed> = u32;`), that parameter's domain and trait bounds are still enforced and cannot be skipped.

```flurry
typealias Guarded<T :- Allowed> = u32;

comptime fn checked_guarded(ty: Type) -> Type {
    -- Even though Guarded's body returns u32 without mentioning T,
    -- checked_guarded(char) MUST fail because char does not implement Allowed.
    Guarded<ty>
}

comptime {
    assumes checked_guarded(bool) == u32;
}
```

#### Formation Check Ordering for Parameterized `typealias`

| Step | Action | Failure Behavior |
|---|---|---|
| 1 | Evaluate explicit arguments once each in source order | Early `return` or error aborts immediately; defaults & body never run |
| 2 | Evaluate omitted default parameters in declaration order | Rejects self-reference, forward reference, or domain mismatch |
| 3 | Check all declared parameter domains and trait bounds (including unused parameters) | Fails invocation **before** copying or unfolding alias body |
| 4 | Instantiate alias body in a private per-call IR copy | Produces final `Type` with zero added alias identity |

## Using `newtype` Values as `comptime` Inputs

A `newtype` value can be supplied as an explicit `comptime` parameter to a runtime function. Omitted default parameters, default parameters aliasing earlier parameters, and computed parameter-pack expansions all preserve the exact nominal wrapper identity. Even when specialization erases the compile-time parameter slot from the runtime ABI, the generated specialization key records the wrapper declaration, its type/value arguments, and its underlying representation value:

```flurry
newtype Flag = bool;
newtype Policy = Flag;

comptime fn make_policy() -> Policy {
    false.as(Flag).as(Policy)
}

fn enabled(
    comptime .policy: Policy = true.as(Flag).as(Policy),
    comptime .alias: Policy = policy,
) -> bool {
    alias.as(Flag).as(bool)
}

fn default_enabled() -> bool { enabled() }
fn configured_enabled() -> bool { enabled(.policy = make_policy()) }
```

- `default_enabled()` returns `true` and `configured_enabled()` returns `false`.
- Inside frozen specialization keys, `Policy`, `Flag`, and `bool` remain three distinct identities—layered wrapping never collapses simply because all three share a `bool` representation.
- Once a generic runtime function receives its concrete type arguments, it may invoke a `comptime` factory returning a `newtype` value and pass that value into another specialized runtime instance.

### Staging Representation Verification and Callback Boundaries

- **Step-by-step representation verification**: Staging consults checked `newtype` representation declarations to distinguish wrapping (`Underlying -> Newtype`) from unwrapping (`Newtype -> Underlying`) and validates every step's exact representation type. Missing layouts, representation mismatches, or inverted cast directions fail before constructing an instance key—staging never treats an arbitrary cast targeting a nominal type as a `newtype` wrap, and representation queries never unfold ordinary normal-form heads.
- **Named comptime callbacks vs. mutable closures**: A `newtype` wrapping a named `comptime` callback may participate in call-site type computation with its callback dependencies recursively preserved. Wrapping does **not**, however, grant an immutable snapshot representation to a closure capturing mutable state—mutable closures, raw pointers, and linear/drop resources remain bound by their own memory and cross-stage delivery rules.

```flurry
pure comptime fn pick_word() -> Type {
    u32
}

newtype TypeProducer = pure comptime fn() -> Type;

comptime fn invoke_producer(p: TypeProducer) -> Type {
    let f = p.as(pure comptime fn() -> Type);
    f()
}

comptime {
    let producer = pick_word.as(TypeProducer);
    assumes invoke_producer(producer) == u32;
}
```

Here `TypeProducer` wraps the named `pure comptime fn` `pick_word` and carries its dependency cleanly through call-site type computation. Conversely, wrapping a closure that captures mutable local state in a `newtype` never turns that closure into a freezable cross-stage snapshot; its stage and memory eligibility remain governed by the closure environment and resource contracts.

#### Staging Key Structure for Layered `newtype` Inputs

When `enabled` is specialized in the example above, the frozen comptime inputs preserve the entire nominal wrapper stack:

```text
default_enabled()    -> specialization key: Policy(Flag(true: bool))
configured_enabled() -> specialization key: Policy(Flag(false: bool))
```

Compare what happens on invalid staging casts:

| Staging Cast | Valid? | Reason |
|---|---|---|
| `true.as(Flag)` | Yes | Matches declared direct wrap edge `bool -> Flag` |
| `flag.as(Policy)` | Yes | Matches declared direct wrap edge `Flag -> Policy` |
| `true.as(Policy)` | **No** | Skips intermediate `Flag`; not a single direct representation edge |
| `Identity<Flag>` representation query | **No** | Normal-form head `Identity` is never unfolded to look up `Flag`'s layout |

## Design Comparison with Other Systems Languages

- **Rust**: Single-field tuple structs (`struct UserId(u32);`) establish nominal identity, while `#[repr(transparent)]` opts into ABI representation transparency; `type Alias = T;` creates transparent aliases. See [Rust Type Aliases](https://doc.rust-lang.org/reference/items/type-aliases.html) and [Rust Type Layout](https://doc.rust-lang.org/reference/type-layout.html).
- **C++**: Wrapper classes create distinct nominal types (with representation and ABI guarantees governed by standard-layout/class rules); `using Alias = T;` and alias templates create transparent names. See [C++ Alias Templates](https://eel.is/c++draft/temp.alias).
- **C**: `typedef` introduces transparent aliases only; nominal separation requires wrapping in a `struct`.
- **Zig**: Assigns `type` values to `const` identifiers for transparent naming, and uses `struct` or `enum(T)` for distinct types.

Flurry's `newtype` guarantees **both** direct representation identity (size, alignment, valid value encodings) and complete interface/member isolation simultaneously, with explicit module-scoped or `pub` representation edges via `.as(...)`.

## Runtime Implementation Guidance

- **Storage reuse without behavior leakage**: Lowering may share the exact physical storage layout and register ABI of the underlying type, while keeping all method dispatch, trait tables, and drop behavior strictly keyed to the `newtype`'s own nominal identity.
- **Zero-instruction casts keep static boundaries**: Whether `x.as(Newtype)` or `x.as(Underlying)` emits machine instructions or lowers to a zero-cost register move is decided by valid lowering; even a zero-instruction conversion must preserve the static nominal identity transition throughout elaboration, verification, and drop checking.

## Compiler Implementation Guidance

### Core Architecture: Alias Resolution vs. Nominal Representation Edges

- A `typealias` resolves transparently to its target type after discharging formation obligations.
- A `newtype` stores an independent nominal declaration identity plus a single **direct representation edge** to its underlying type. Structural field lookup, method resolution, and trait resolution must **never** traverse that representation edge automatically.
- Type equality, layout queries, `.as(...)` casts, and member resolution each query only the specific facet they are authorized to read.
- Baseline acceptance tests must verify all six properties together:
  1. `typealias` equality (`Count == u32`);
  2. `newtype` inequality (`UserId != u32`, `UserId != OrderId`);
  3. Identical size/alignment layout (`Type.size_of(UserId) == Type.size_of(u32)`);
  4. No inherited fields or methods;
  5. No automatically inherited traits;
  6. Valid bidirectional `.as(...)` conversion respecting visibility, `Linear`, and `Drop` rules.

### `SemanticPool` / FCU Ordered Parameter Domains and Value Parameters

In the shared `SemanticPool` and FCU representation, every `newtype` descriptor stores an **ordered parameter domain list** distinguishing `Type` binders from comptime value binders:

- Later parameter domains may depend on earlier `Type` parameters (e.g., `<T, tag: T>`).
- Undeclared parameter references, forward references, sort mismatches (supplying a value where a `Type` is expected or vice versa), and arity mismatches are rejected at declaration checking.
- Representation substitution preserves value indices and opaque normal-form heads: even when two instantiations share the same underlying physical representation, distinct value indices produce distinct types with **no** direct cast between them.
- Parameter domains participate in canonical S-expression dumps and copy budgets, with a dedicated domain-validation entry point for completed arguments.

#### Source-Level Value Clauses on `newtype`

Source `newtype` declarations support value parameters, domains dependent on earlier `Type` parameters, and default arguments; concrete IIR layout computation and comptime value validation share the exact same parameter domain table:

```flurry
newtype Flag<tag: bool> = bool;

fn read(value: Flag<true>) -> bool { value.as(bool) }

fn run() -> bool { read(true.as(Flag<true>)) }
```

- `Flag<false>` cannot be passed to `read`, even though both `Flag<true>` and `Flag<false>` wrap `bool`.
- In `newtype Tagged<T, tag: T> = T;`, the second argument is validated strictly against the chosen `T`; fixed-width integer domains reject out-of-range values rather than silently truncating them.
- A `newtype` wrapper stored inside a `comptime` constant may be unwrapped during `comptime` evaluation; crossing into runtime still obeys the standard `Splice` protocol—nominal `.as(...)` conversions never bypass cross-stage rules.

#### Rejected Value-Indexed `newtype` Cases

```flurry
newtype Tagged<T, tag: T> = T;

-- Rejected: Flag<false> and Flag<true> have distinct nominal identities despite both wrapping bool
fn wrong_index(v: Flag<false>) -> bool {
    read(v)
}

-- Rejected: no direct cast across distinct value indices (must unwrap to bool, then wrap if permitted)
fn direct_cross_index(v: Flag<false>) -> Flag<true> {
    v.as(Flag<true>)
}

-- Rejected: 256 overflows u8; fixed-width value indices never silently truncate
typealias BadByteTag = Tagged<u8, 256>;
```

#### Ordered Parameter Domain Validation Rules (`SemanticPool` / FCU)

| Invalid Parameter Declaration | Rejected Stage | Diagnostic Reason |
|---|---|---|
| `newtype Bad<x: U, U> = bool;` | Declaration check | Forward reference: `x` references `U` before `U` is declared |
| `newtype Bad<x: Unknown> = bool;` | Declaration check | Undeclared domain reference `Unknown` |
| `newtype Bad<T, .x: T = x> = T;` | Declaration check | Self-referential default parameter `.x` |
| `Tagged<bool, u8>` | Call / type check | Sort mismatch: supplied `Type` (`u8`) where value of type `bool` is required |
| `Tagged<u8, true>` | Call / type check | Domain mismatch: `true: bool` does not inhabit `u8` |
| `Flag<true, false>` | Call / type check | Arity mismatch: expected 1 argument, received 2 |

### Nested `newtype` Parent Captures and Identity Ordering

Nested `newtype` declarations capture both `Type` and value parameters from enclosing containers. Captured parent parameters participate in the nested type's identity and may appear in the nested type's own parameter domains, defaults, and underlying representation:

```flurry
struct Holder where T, tag: T {
    pub newtype Wrapped<.value: T = tag> = T;
}

fn read(value: Holder<bool, false>.Wrapped) -> bool {
    value.as(bool)
}

fn run() -> bool {
    read(true.as(Holder<bool, false>.Wrapped<.value = false>))
}
```

Key invariants:

- Omitting `.value` (using default `tag = false`) and explicitly writing `.value = false` yield the **exact same** nominal type identity.
- Passing `.value = true` or changing the parent to `Holder<bool, true>` produces an incompatible type and is rejected by `read`.
- **Internal identity order vs. domain-checking order**:
  - Canonical internal identity stores arguments in the order `[self_args..., parent_captures...]`;
  - Domain validation checks binders in **lexical scope order**—validating `parent_captures` first, then `self_args`—so self-parameter domains can depend on parent captures cleanly.
- General program-level preconditions (`requires` over runtime state) do not automatically enter PTC via this mechanism.

#### Identity Order vs. Validation Order Table

| Operation | Parameter Order Used | Rationale |
|---|---|---|
| Canonical nominal identity key | `[self_args..., parent_captures...]` | Keeps member-local arguments grouped ahead of captured enclosing environment |
| Parameter domain validation | `[parent_captures..., self_args...]` | Follows lexical scope so `self_args` domains and defaults can depend on `parent_captures` |
| Omitted default evaluation | Declaration order within `self_args`, reading `parent_captures` from completed parent | Prevents forward references while allowing defaults to read parent values |

### Dynamic Nominal Type Construction and Argument-Pack Expansion

Call-site nominal type construction supports comptime value arguments as well as static type positions, allowing ordinary `comptime fn`s to compute and return distinct nominal types dynamically:

```flurry
comptime fn Wrapped(tag: bool) -> Type {
    Holder<bool, tag>.Wrapped
}

fn use_wrapped(value: Wrapped(false)) -> bool {
    value.as(bool)
}
```

#### Unified Evaluation Pipeline for Nominal Construction and Packs

Across `struct`, `enum`, and `newtype` (including independent value domains, static `Type` arguments, and nested parent value captures), dynamic construction obeys one unified pipeline:

1. **Parent before member**: Evaluate and validate the outer container completely before evaluating member arguments.
2. **Single-pass source-order evaluation**: Every explicit positional argument, named argument, and spread/pack producer (`...expr`) executes **exactly once in source order**.
3. **Computed mixed-tuple packs**: A computed tuple pack may mix `Type` and value elements, preserving each field's exact `Type`/value sort. Structural tuple destructuring reads the pack without unfolding any bound `Tuple` normal-form head. Even an **empty pack** executes its producer so observable comptime side effects still run.
4. **Deferred contextual inputs for dependent domains**: When a value argument's domain depends on a `Type` parameter that has not yet been supplied (for instance, a positional or named value argument appearing *before* a later named `Type` argument or a later `Type`-producing pack):
   - Already-typed value expressions keep their concrete types and defer domain verification until the `Type` input arrives;
   - Contextual inputs—untyped integer literals, `if`, `match`, and block expressions whose typing depends on the target domain—are staged after executing their source-order control flow and finalized once the `Type` parameter is ready, **without replaying prior side effects**.
   - Already-typed integer values inside a computed pack retain their original type and are **never** silently reinterpreted as a different integer width. (Deferred contextual typing is restricted to these specified contextual constructs, never arbitrary delayed elaboration.)
5. **Defaults after explicit inputs**: Omitted defaults evaluate in **declaration order** after all explicit arguments and may read earlier evaluated arguments without re-evaluating them. If a default `Type` resolves an earlier staged contextual literal, that literal finalizes without replaying side effects.
6. **Complete validation before export**: The interpreter validates all parameter domains and formation conditions before returning the constructed `Type`; any failure aborts without leaking a half-constructed type.

#### Computed Pack Expansion with Comptime `self` Value Reference

```flurry
newtype Flags<a: bool, b: bool> = bool;

struct FlagState { value: bool }

impl FlagState {
    comptime fn packet(self) -> Tuple<bool, bool> {
        self.value = not self.value;
        (self.value, not self.value)
    }
}

comptime fn Selected() -> Type {
    var flag = FlagState { value: false };
    Flags<...flag.packet()>
}
```

`Selected()` evaluates `flag.packet()` **once**, updating `flag.value` in place through comptime `self` value-reference semantics (with zero comptime pointers), and returns `Flags<true, false>`. Pack arity mismatches, element domain mismatches, and attempting to spread a non-tuple value are all statically rejected.

#### Exact Value-Type Checking on Dynamic Dependent Domains

```flurry
newtype Tagged<T, value: T> = T;

comptime fn TaggedBool(ty: Type, value: bool) -> Type {
    Tagged<ty, value>
}
```

- `TaggedBool(bool, true)` succeeds and returns `Tagged<bool, true>`.
- `TaggedBool(char, true)` fails during comptime invocation because `true: bool` does not inhabit `char`.
- Construction validates both that the finalized value lies within the target domain and that the expression's actual type matches `T`—for example, a `u8` and a `u16` are never conflated merely because both encode as integer indices internally. Normal-form heads are not unfolded, and domain checking does not turn into a runtime program-verification proposition in PTC.

#### Nested Dependent Member Domains

```flurry
struct Container where T, enabled: bool {
    pub newtype Entry<value: T, .copy: T = value> = T;
}

comptime fn SelectedEntry(ty: Type, enabled: bool, value: bool) -> Type {
    Container<ty, enabled>.Entry<value>
}
```

`SelectedEntry(bool, false, true)` produces `Container<bool, false>.Entry<true>` (with `.copy = true`); calling `SelectedEntry(char, false, true)` fails on member domain mismatch. Even if called from inside another `Container` instantiation, the explicitly selected parent `Container<ty, enabled>` determines the member's domain, never the caller's enclosing `Container` instance.

#### Early Exit (`return`) Inside Pack Expansion

Early control-flow exits inside an argument pack (such as `Flag<...do { return result; (false,) }>`) immediately return from the enclosing `comptime fn`, skipping all subsequent arguments, defaults, and nominal type construction. The unreachable tail expression `(false,)` is still type- and width-checked; when no tail expression exists after an unconditional exit, an unambiguous single target parameter width may be used for checking, without arbitrarily partitioning multiple unknown packs.

```flurry
newtype Flag<a: bool> = bool;

comptime fn maybe_flag(early: bool) -> Type {
    Flag<...do {
        if early {
            return Flag<true>;
        }
        (false,)
    }>
}

comptime {
    assumes maybe_flag(true) == Flag<true>;
    assumes maybe_flag(false) == Flag<false>;
}
```

#### Named Value Argument Preceding a `Type`-Supplying Pack

When a named value argument appears *before* a computed pack that later supplies its dependent `Type` parameter, source-order execution and deferred contextual finalization work together without replaying side effects:

```flurry
newtype Indexed<T, .value: T = 0> = bool;

struct Counter { steps: u32 }

impl Counter {
    comptime fn next_type(self) -> Tuple<Type> {
        self.steps = self.steps + 1u32;
        (u8,)
    }

    comptime fn bump_and_literal(self) -> u32 {
        self.steps = self.steps + 10u32;
        self.steps
    }
}
```

Step-by-step trace when evaluating an argument list where a contextual value precedes a `Type`-providing pack:

1. Execute any side effects in the earlier value argument **once** in source order, staging any untyped contextual integer literal (`7`, `if ... { 7 } else { 255 }`) without prematurely picking a default integer width.
2. Execute the pack producer **once** in source order, extracting the concrete `Type` (`u8`) without unfolding any bound `Tuple` normal-form head.
3. Finalize the staged contextual literal against `u8` (checking **all** branches against `u8`'s exact range `0..=255`) **without replaying** step 1's side effects.
4. Evaluate any remaining omitted defaults in declaration order, run complete domain and formation checks, and return the finalized `Type`.

### Contextual Integer Literals and Branch Exhaustiveness in Nominal & Alias Arguments

When an untyped integer literal (or conditional/block yielding integer literals) fills a parameter whose domain is a dynamic `Type` variable `T`, **every branch** is validated against the concrete `T`—not merely the dynamically taken branch:

```flurry
newtype Indexed<T, value: T> = bool;

comptime fn ByteIndexed(ty: Type, choose: bool) -> Type {
    Indexed<ty, if choose { 7 } else { 255 }>
}
```

- `ByteIndexed(u8, true)` checks **both** `7` and `255` against `u8` and returns `Indexed<u8, 7>`.
- Changing the untaken branch `255` to `256` causes `ByteIndexed(u8, true)` to **fail**: literal domain legality never depends on which branch happens to execute at comptime.
- Conversely, an already-typed `u16` value is never implicitly coerced to `u8` via contextual typing.
- In FCU IR, nominal construction retains the full contextual input representation (literal spelling, blocks, branches, and source spans) in dumps, and finalizing deferred contextual inputs never replays already-executed side effects.

#### Omitted Default Parameters With Dependent Contextual Literals

The exact same rule applies to omitted defaults whose domain depends on an earlier `Type` parameter:

```flurry
newtype Indexed<T, choose: bool, .value: T = if choose { 7 } else { 8 }> = bool;

comptime fn DefaultIndexed(ty: Type) -> Type {
    Indexed<ty, true>
}
```

`DefaultIndexed(u8)` produces `Indexed<u8, true, .value = 7>`. Replacing the untaken `8` with `256` still causes `DefaultIndexed(u8)` to fail. Defaults may also directly reference earlier value parameters or chain across multiple default parameters—reading already-evaluated values without re-executing their source expressions.

#### Direct Nominal Parent Projection Reusing Contextual Construction

Member projection from a direct nominal parent (such as `Parent<ty, 7>.Wrapped`) reuses this exact contextual construction path:

1. Resolve `ty` and type-check contextual literal `7` against `ty`;
2. Complete any parent default parameters referencing `7`;
3. Verify parent formation conditions (aborting before member arguments if parent checking fails);
4. Project `Wrapped` by reading the completed parent type's parameters without re-executing parent inputs or computed packs.

#### Contextual Literal Finalization Matrix

| Input Form | Dynamic `T = u8` | Dynamic `T = u16` | Already-Typed `7u16` Passed to `T = u8` |
|---|---|---|---|
| Bare literal `7` | Valid (`7u8`) | Valid (`7u16`) | **Rejected** (`u16 != u8`, no implicit narrowing) |
| `if choose { 7 } else { 255 }` (`choose = true`) | Valid (`7u8`, both `7` and `255` fit `u8`) | Valid (`7u16`) | N/A |
| `if choose { 7 } else { 256 }` (`choose = true`) | **Rejected** (`256` overflows `u8` in untaken branch!) | Valid (`7u16`) | N/A |
| Default `.value: T = if choose { 7 } else { 256 }` | **Rejected** on `T = u8` even when `choose = true` | Valid (`7u16`) | N/A |
| Typed value inside computed pack `(7u16,)` | **Rejected** (`u16` in pack is never re-typed as `u8`) | Valid (`7u16`) | **Rejected** |

### Transparent Aliases With Value Parameters, Open Abstract Parameters, and Member Aliases

#### Open Abstract Parameters in Transparent Aliases

Transparent aliases keep abstract parameters open during declaration checking:

- Both `typealias Alias<T> = Parent<T>;` (preserving a parent default literal that depends on `T`) and `typealias Alias<T> = Parent<T, 7>;` (preserving an explicit contextual literal `7`) defer integer-width selection until concrete instantiation.
- Multi-layer transparent aliases follow the same rule recursively, never unfolding normal-form heads and **never** sharing finalized contextual literal typing across distinct concrete instantiations.

#### Value Parameters and Named Defaults on Source `typealias`

```flurry
newtype Indexed<flag: bool, .copy: bool = flag> = bool;
typealias Alias<flag: bool, .copy: bool = flag> = Indexed<flag, .copy = copy>;

comptime fn Build(flag: bool) -> Type {
    Alias<flag>
}

fn read(value: Indexed<true, .copy = true>) -> bool {
    value.as(bool)
}

fn example() -> bool {
    read(true.as(Build(true)))
}
```

Normative rules for value-parameterized transparent aliases:

1. Explicit arguments evaluate **once each in source order**; defaults read already-bound prior inputs.
2. The alias body may reorder or reference bound inputs multiple times without re-evaluating any call-site argument expression.
3. Even an input parameter unused by the alias body must satisfy its declared domain and formation conditions.
4. Declaration checking rejects self-referential defaults, forward-referencing defaults, and statically known type errors; formation conditions run before unfolding the body.
5. Dynamic dependent inputs (`typealias Alias<T, value: T> = Indexed<T, value>;`) retain contextual structure across literals, conditional branches, and defaults until `T` is concrete, checking all branches and integer ranges without prematurely defaulting literals to a fixed integer type.

#### Member Aliases Reading Parent Value Inputs and Formation Captures

A nested `typealias` inside a container can read completed parent value arguments in its defaults, body, and formation trait bounds:

```flurry
newtype Indexed<T, value: T> = bool;

struct Parent where T, value: T {
    pub typealias Alias<.copy: T = value> = Indexed<T, copy>;
}

comptime fn Build(value: u8) -> Type {
    Parent<u8, value>.Alias
}
```

- `Parent<u8, value>` is constructed and checked once; `Alias` reads `value` from the completed parent type (overridable via explicit `.copy = ...`).
- Accessing `Alias` through a transparent alias of `Parent` preserves the exact same single-evaluation and environment semantics.
- Outer parent value indices (such as a parent's `flag: bool`) may also appear inside a member alias's formation trait bounds (such as `Allowed<flag>`): formation checking extracts the captured parent arguments first, then checks the member's own arguments—remaining strictly within type-level PTC checking rather than runtime program-state specifications.

```flurry
trait Allowed where flag: bool {}
impl Allowed<true> for u8 {}

struct GatedParent where flag: bool {
    pub typealias GatedAlias<T :- Allowed<flag>> = T;
}

comptime {
    -- Valid: parent capture flag = true satisfies u8 :- Allowed<true>
    assumes GatedParent<true>.GatedAlias<u8> == u8;
}

-- Rejected: parent capture flag = false requires u8 :- Allowed<false>, which has no impl
comptime fn bad_gated() -> Type {
    GatedParent<false>.GatedAlias<u8>
}
```

#### Dynamic Parent Inputs and Isolated Per-Call Body Instantiation

Generalizing `Build` to accept a dynamic `Type`:

```flurry
comptime fn Build(ty: Type) -> Type {
    Parent<ty, 7>.Alias
}
```

When `Build(u8)` runs:

1. `Parent<ty, 7>` finalizes contextual literal `7` against `u8` and completes parent construction;
2. `Alias` reads the finalized value, checks its own formation conditions, and instantiates its body in a **private per-call IR copy** with that concrete type environment, yielding `Indexed<u8, 7>`.
3. Nested transparent aliases inherit the same concrete type environment.
4. Because each call instantiates into a private IR copy, a failed call never pollutes subsequent calls—and if formation checking fails, the alias body is neither copied nor executed.
5. Arguments supplied directly to an alias (`Alias<ty, 7>`) and defaults depending on `ty` use the exact same deferred contextual typing path.

#### Spread/Pack Order and Lifetime on Transparent Aliases

Argument-pack expansion on transparent aliases obeys identical source-order and lifetime rules:

- If a named value argument appears *before* a computed pack that supplies its `Type` domain, the compiler executes the value argument's control flow and side effects once in source order, evaluates the pack next, and then finalizes the staged contextual literal once the `Type` domain is ready—without replaying earlier side effects.
- An early `return` inside any argument skips all remaining arguments, defaults, and the alias body.
- Local alias parameter bindings are released cleanly on normal completion, error, or early return and never leak into the caller's lexical scope.

```flurry
newtype Indexed<T, value: T> = bool;
typealias IndexedAlias<T, .value: T = 0> = Indexed<T, value>;

comptime fn alias_early_exit(stop: bool) -> Type {
    IndexedAlias<...do {
        if stop {
            return Indexed<u8, 1>;
        }
        (u16,)
    }, .value = 7>
}

comptime {
    assumes alias_early_exit(true) == Indexed<u8, 1>;
    assumes alias_early_exit(false) == Indexed<u16, 7>;
}
```

When `stop == true`, `return Indexed<u8, 1>` exits `alias_early_exit` immediately: `.value = 7` is never evaluated, `IndexedAlias`'s defaults never run, its body is never instantiated, and no temporary parameter bindings leak into the enclosing scope.

#### Non-Sharing Verification Across Distinct Concrete Types

```flurry
newtype Indexed<T, value: T> = bool;
typealias At<T, .value: T = if true { 7 } else { 255 }> = Indexed<T, value>;

comptime fn Build(ty: Type) -> Type {
    At<ty>
}
```

- `Build(u8)` yields `Indexed<u8, 7>` and `Build(u16)` yields `Indexed<u16, 7>`.
- Changing the untaken branch `255` to `256` causes `Build(u8)` to **fail** (because `256` overflows `u8`) while `Build(u16)` continues to **succeed**—confirming that distinct concrete instantiations never share finalized default typing.
- The same isolation holds for member aliases whose parameter domains come from dynamic parents (both explicit contextual literals and default contextual literals), preserving the strict lexical boundary that explicit arguments evaluate in the **caller's environment** while defaults evaluate in the **selected parent's environment**.

### Comprehensive Compiler Verification Checklist for `newtype` and `typealias`

| Verification Domain | Required Passing Case | Required Rejection / Guardrail Case |
|---|---|---|
| **Identity & layout** | `typealias` equals target; `newtype` distinct yet same `size_of`/`align_of` | No cast between unrelated same-size types or distinct `newtype`s over same base |
| **Encapsulation & resources** | `= pub T` allows cross-module `.as(...)`; defining module wraps/unwraps private `newtype` | External `.as(...)` on private or `Linear` `newtype`; safe `.as(Underlying)` bypassing `Drop` |
| **Member & trait isolation** | Inherent `impl` on `newtype` (including struct value params) resolves cleanly | Direct field/method/trait access inherited from underlying type without `.as(...)` |
| **Nested captures** | `Holder<bool>.Wrapped` != `Holder<char>.Wrapped`; explicit args use caller scope, defaults use selected parent scope | Missing outer precondition fixed only at call site; visibility bypassed by passing outer args |
| **Dynamic construction & packs** | Mixed `Tuple` packs evaluated once; empty pack executes side effects; early `return` skips later args | Pack width mismatch; non-tuple spread; unfolding bound `Tuple` normal-form head |
| **Contextual literals** | `At<u8>` vs. `At<u16>` finalize independently without cross-call sharing | Untaken-branch overflow (`256` in `u8`); already-typed `u16` coerced to `u8`; side-effect replay |
| **Formation & isolation** | Unused constrained `typealias` parameter still checked before unfolding; per-call private IR copy | Formation failure leaking partial state to later calls; unfolding normal-form head to look up members |
| **Staging & comptime inputs** | Layered `Policy(Flag(bool))` key preserved across defaults and specialization | Multi-hop `.as(...)` skipping intermediate wrapper; mutable closure receiving snapshot representation |
