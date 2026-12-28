# Parameter Stages and Clauses

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/comptime_fn.md)

## Introduction

The inputs to a function do not necessarily become available at the same point in program execution. Type parameters and compile-time configuration values can select a concrete function instance ahead of time, while ordinary runtime arguments arrive only when the compiled program runs. Between those two worlds, `quote` inputs preserve runtime symbols and their binding environments so that compile-time operations can inspect, organize, and describe code without attempting to read values that only exist in the future.

Flurry separates two questions that are often conflated in surface syntax:

1. **Instance selection (compile-time staging):** Which concrete specialization, type signature, and code body are selected before runtime begins?
2. **Instance execution (runtime or compile-time evaluation):** When that selected instance is actually invoked, which values are supplied, in what order are expressions evaluated, and what resource or effect contracts govern execution?

Keeping these two questions distinct makes dependent-type interfaces, generic methods, deferred signatures (`defer`), variadic parameter packs, and staged code generation straightforward to read and reason about. A single declaration can seamlessly combine compile-time clauses, ordinary `comptime` parameters, `quote` bindings, and runtime arguments while maintaining an explicit, checkable boundary between stages at every point in the signature and body.

This chapter specifies:

- The grammar and syntactic forms of `comptime fn`, normal-form heads, `comptime` and `quote` parameters, clause parameters, optional clauses, and trait-bound shorthands;
- The formal staging rules governing execution phases, enclosing-type value parameters in member functions, declaration dependency order vs. call-site evaluation order, bare identifier disambiguation, value clauses on ordinary functions and traits, positional unpacking of clause inputs, `quote` inputs, and default-value purity policies;
- Comprehensive valid and rejected examples covering open signatures, `defer` annotations, normal-form preservation, trait-bound shorthands, and memory-effect predicates;
- Objective comparisons with Rust, Zig, C, and C++;
- Runtime lowering guidelines and detailed compiler implementation invariants—including closed nominal values, higher-order `comptime` callbacks, live closure graphs, mixed comptime/runtime destructuring, and interleaved generic inference.

---

## Grammar

The surface productions for compile-time functions, staged parameters, clause declarations, and normal-form heads are:

~~~text
comptime_function -> pure? comptime fn id(parameter*) (-> result)? clauses? (block | (= expr))
comptime_param -> comptime parameter
quote_param -> quote parameter
trait_bound_decl_clause -> id :- expr
quote_decl_clause -> quote decl_clause
optional_decl_clause -> .id : expr = expr
normal_form_head_def -> pure comptime fn id<parameter*> (-> result)? clauses? (block | (= expr))
~~~

### Syntactic Structure and Reuse of Expressions

Clause parameters, ordinary formal parameters, and return types all reuse Flurry's general expression grammar. There is no separate "type-only expression sublanguage" detached from normal expressions: type annotations, dependent domains, default clause values, and normal-form applications are parsed uniformly as expressions and checked against their expected domains during elaboration.

Parameter lists establish scope and dependency in strict left-to-right declaration order:

- Clause parameters are introduced sequentially; each later clause parameter may reference earlier clause parameters.
- Ordinary formal parameters are introduced sequentially under the bindings of all clause parameters; each later ordinary parameter may reference both clause parameters and earlier ordinary parameters.
- The return type (`-> result`) and result-side contracts may reference both clause parameters and ordinary formal parameters.

### Production Breakdown

| Production | Syntactic Form | Semantic Role |
|---|---|---|
| `comptime_function` | `pure? comptime fn id(...) (-> R)? clauses? ...` | Declares a compile-time function invoked via parentheses `(...)`; executes at compile time to produce a value or `Type`. |
| `normal_form_head_def` | `pure comptime fn id<...> (-> R)? clauses? ...` | Declares a normal-form head applied via angle brackets `<...>`; preserves its head and arguments rather than unfolding its body into an ordinary call result. |
| `comptime_param` | `comptime parameter` | Marks an ordinary parameter on a runtime (or general) function as compile-time staged, selecting an instance without passing a runtime argument slot. |
| `quote_param` | `quote parameter` | Marks a parameter as carrying quoted code or a runtime symbol binding rather than an evaluated runtime value. |
| `trait_bound_decl_clause` | `id :- expr` | Shorthand clause introducing a `Type` parameter `id` together with positive trait bound(s) `expr`. |
| `quote_decl_clause` | `quote decl_clause` | Introduces a clause parameter that carries a runtime symbol/binding description (e.g., for runtime-dependent types or predicates). |
| `optional_decl_clause` | `.id : expr = expr` | Declares a named optional clause parameter with an explicit domain and default expression, overrideable via `.id = value`. |

### Valid and Rejected Syntactic Forms

The syntax distinguishes parenthesized compile-time functions from angle-bracketed normal-form heads and restricts shorthand forms to their defined grammatical positions:

~~~flurry
-- Valid: ordinary comptime function (executes body when called with parentheses)
pure comptime fn Identity(T: Type) -> Type { T }

-- Valid: normal-form head (preserves head when applied with angle brackets)
pure comptime fn Wrapped<T> -> Type { T }

-- Valid: optional clause parameter with dependent default and trait-bound shorthand
fn make_pair(first: T, second: U) -> Tuple<T, U>
where T :- Copy, .U: Type = T
{
    (first, second)
}

-- Rejected: normal-form head definitions must be `pure comptime fn`;
-- omitting `pure` on an angle-bracket head definition is invalid.
-- comptime fn ImpureHead<T> -> Type { T }

-- Rejected: negative trait requirements cannot be written inside `:-` shorthand;
-- write `where T, requires not (T :- Copy)` instead.
-- fn non_copy_only(value: T) where T :- !Copy { ... }
~~~

---

## Formal Definition

### Definition Kinds and Execution Stages

Execution stage is an explicit property of a declaration, never guessed heuristically from whether its inputs happen to be constants:

1. **Explicit `comptime fn`**: A function declared with `comptime fn` executes at compile time. Calling it produces a compile-time result (which may be a scalar, aggregate, closure, quoted code, or `Type`).
2. **Parameterized definitions with `where` clauses**: Any definition carrying clause parameters corresponds conceptually to an outer compile-time definition that receives those clause arguments and selects an instance. The result of supplying those clause arguments retains the underlying definition's own kind: it may be an ordinary runtime function, a `quote fn`, a `struct`, an `enum`, a `trait`, or another compile-time definition.
3. **Runtime bodies remain runtime**: Because clause application only selects an instance, the body of a parameterized runtime function does **not** automatically execute at compile time, even when all of its clause inputs and ordinary arguments are compile-time constants.
4. **Staged parameters on ordinary functions**: Placing `comptime` on a parameter of an ordinary runtime function restricts only that input's stage (so its value participates in selecting and specializing the instance); it does not turn the enclosing function into a `comptime fn`. Likewise, the code-splicing rules of `quote fn` do not classify a `quote fn` as a `comptime fn`.
5. **Deriver functions (`derive fn`)**: The parameters of a `derive fn` follow `comptime fn` parameter rules. The deriver runs at compile time to generate trait implementations, while the execution stage of each generated method is determined by that method and implementation itself (e.g., runtime `impl` methods run at runtime; `comptime impl` methods run at compile time).
6. **Normal-form heads**: Angle-bracket application of a `normal_form_head_def` (`Head<args...>`) preserves the head identity and its arguments; it does not unfold the function body to obtain an ordinary call result. When a `typealias` points to such an application, the alias preserves that same semantic boundary—aliasing `Wrapped<u32>` still names `Wrapped<u32>`, not `u32`. For the complete distinction between ordinary `comptime` calls and normal-form applications, see the section on normal-form heads and clause parameters in [Purity and Normal Form](../comptime/purity-and-normal-form.md).

#### Stage Delivery Table

The following table summarizes what each interface construct supplies at compile time versus what survives to runtime:

| Construct in Interface | Obtained at Compile Time | Obtained at Runtime |
|---|---|---|
| Clause type parameter `T` | The `Type` identity and its available trait constraints | No runtime `Type` value is passed |
| Clause value parameter | The instantiation input value and its dependency relations | Necessary object relationships retained according to actual dependency rules |
| Ordinary function's `comptime` parameter | The value selecting this concrete instance | Remaining ordinary runtime parameters and the specialized instance body |
| Ordinary parameter | Declared type and operation/resource contracts | The value supplied by this specific runtime call |
| `quote` input | Code/symbol representation and its binding relations | The actual runtime object used by the program after splicing |
| `quote fn`'s `implicit quote` input | Contextual binding correspondence | The corresponding runtime binding in the caller's environment |

#### Orthogonality of Supply Mode and Stage

Whether an argument is supplied explicitly by the caller (positionally, by name, implicitly, via default, or via variadic collection) is checked **independently** from which stage it belongs to:

- `implicit comptime` parameters must resolve to a compile-time value at the call site; implicit resolution never downgrades a `comptime` requirement to runtime.
- `comptime` optional parameters (e.g., `comptime .flag: bool = true`) must receive a compile-time value when explicitly overridden; supplying an argument by name (`.flag = expr`) does **not** exempt `expr` from the compile-time stage requirement.
- `comptime` variadic collection parameters (`comptime ...items: Tuple<...>`) must collect compile-time elements (or receive a compile-time aggregate via named supply `.items = ...`).

| Supply Mode | Runtime Parameter | `comptime` Parameter | `quote` Parameter |
|---|---|---|---|
| Positional (`arg`) | Runtime value | Must be known at compile time | Quoted code or runtime symbol binding |
| Named optional (`.x = arg`) | Runtime value (or runtime default) | Must be known at compile time (or comptime default) | Quoted code/symbol (or quoted default) |
| Implicit (`implicit`) | Resolved from runtime context | Resolved from compile-time context | Contextual runtime binding correspondence (`quote fn`) |
| Variadic collection (`...xs`) | Collected into runtime aggregate | Collected at compile time; `.xs = agg` still requires comptime | Quoted collection / bindings |

~~~flurry
fn pick_branch(a: u32, b: u32, comptime .select_a: bool = true) -> u32 {
    inline if select_a { a } else { b }
}

-- Valid: default is comptime `true`; explicit named override is comptime `false`.
fn valid_calls() -> u32 {
    pick_branch(10, 20) + pick_branch(10, 20, .select_a = false)
}

-- Rejected: named supply `.select_a = flag` does NOT waive the comptime stage check.
fn rejected_call(flag: bool) -> u32 {
    pick_branch(10, 20, .select_a = flag)
}
~~~

---

### Enclosing-Type Value Parameters in Member Functions

Member functions declared inside a parameterized type (such as a `struct` or `enum`) may directly read value parameters declared on their enclosing type. Furthermore, a value parameter's own domain may depend on an earlier type parameter of that same enclosing type.

When a caller selects a member function on a parameterized parent type, the compiler preserves the complete tuple of type and value arguments from the enclosing type. Two instantiations that differ only in a value parameter—for example `Holder<bool, true>` versus `Holder<bool, false>`—select strictly distinct member instances and are never conflated even though their runtime method signatures (`fn() -> bool`) are identical.

~~~flurry
struct Holder where T, tag: T {
    pub comptime fn read_at_comptime() -> T { tag }
    pub fn read() -> T { tag }
    pub fn callback() -> fn() -> T { || tag }
}

fn run() -> bool {
    Holder<bool, true>.read() and not Holder<bool, false>.callback()()
}
~~~

#### Semantic Rules and IR Lowering Boundaries

The binding `tag` in the example above is an **instantiation input**, not a runtime local capture:

1. **Comptime reads vs. runtime constant reconstruction**:
   - In a `comptime` member (`read_at_comptime`), evaluating the call retrieves `tag`'s value directly from the selected instance.
   - In a runtime member (`read`, `callback`), before the instance enters IIR, the compiler reconstructs every already-determined enclosing value parameter read into a constant—including reads nested inside closure bodies such as `|| tag`. Because `tag` is reconstructed as a constant rather than captured from a stack frame, `callback()` returns a capture-free `fn() -> T`.
2. **Domain and range validation**:
   - Value-parameter domains and fixed-width integer ranges are enforced by the enclosing type's construction rules; accessing a member function cannot bypass those checks.
   - Substitution replaces only parameter identity and **never** unfolds normal-form heads.
3. **`BodyIr` value-read node invariants**:
   - A `BodyIr` value-read node cannot hold a `Type` value, an unbound call slot, or a value incompatible with a known scalar domain.
   - Fixed-width integers must satisfy their exact representable range (e.g., `u8` requires `0..=255`).
   - When the value parameter's domain is still abstract (dependent on an uninstantiated type parameter `T`), domain verification is retained until instantiation, and residual call captures enforce the exact same boundary.
   - Constant reconstruction **must** complete before entering IIR; a raw `BodyIr` value-read node must never be handed directly to a runtime backend.
4. **Eager admission on explicit member selection**:
   - Explicitly obtaining a member function instance (either by calling it or taking it as a function value such as `Holder<u8, 300>.read`) checks all inherited value-parameter domains **even if the member's body never reads that value parameter**.
   - This admission check runs **before** querying the instance cache and **before** executing the member body. An invalid instance is never cached and never silently skipped.
   - Dependent domains are substituted with the complete declaration arguments of the selection; record field types and fixed-width integer ranges must match after substitution.
5. **Bodyless runtime declarations**:
   - Runtime function identities without a body (such as external or abstract runtime declarations) follow the exact same admission rules for enclosing value-parameter domains.
   - Obtaining a runtime function's identity at compile time does **not** grant permission to invoke that runtime function at compile time.

| Operation | Enclosing Value Param Read in Body? | Admission Check Timing | Resulting Behavior |
|---|---|---|---|
| `Holder<bool, true>.read_at_comptime()` | Yes | Before cache lookup & execution | Evaluates to comptime `true` |
| `Holder<bool, true>.read()` | Yes | Before cache lookup & lowering | Reconstructs `tag` to constant `true` before IIR |
| `Holder<bool, false>.callback()` | Yes (inside closure) | Before cache lookup & lowering | Reconstructs `tag` inside closure to constant `false` before IIR |
| `Holder<u8, 300>.unused_method` | No | Before cache lookup | **Rejected**: `300` exceeds `u8` domain even though body ignores `tag` |
| `Holder<bool, 7>.read` | Yes | Before cache lookup | **Rejected**: `7` does not inhabit substituted dependent domain `bool` |

~~~flurry
struct TaggedBox where T, tag: T {
    pub fn constant_one() -> u8 { 1 }
}

-- Rejected: even though `constant_one` never reads `tag`, selecting the member
-- validates `tag: T` under `T = bool` before cache lookup or lowering.
fn invalid_selection() -> fn() -> u8 {
    TaggedBox<bool, 42>.constant_one
}
~~~

---

### Dependency Order

Every function declaration establishes bindings in three strictly ordered phases:

1. **Clause parameters (`where ...`)**: Established left to right. Each clause parameter's domain, default expression, and attached constraints may reference earlier clause parameters.
2. **Ordinary formal parameters (`(...)`)**: Established left to right under the completed clause scope. Each ordinary parameter's type and default expression may reference any clause parameter and any earlier ordinary parameter.
3. **Return type and result contracts (`-> result`, `ensures`, `outcomes`)**: Established under the combined scope of all clause parameters and all ordinary formal parameters.

Within this linear dependency chain, later items may depend on earlier items, and **no item may reference a later, not-yet-established item**.

#### Declaration Dependency Order vs. Call-Site Evaluation Order

Declaration dependency order governs **type formation, binding visibility, and default-argument delivery**—it does **not** reorder how explicit runtime arguments are evaluated at a call site:

- At a call site, all **explicit arguments** (positional and named) are evaluated first in **source order**, left to right, each exactly once.
- After explicit arguments have been evaluated, any **omitted optional parameters** have their default expressions computed in **declaration (dependency) order**, reusing the already-obtained explicit bindings.

| Phase | Order | Governed Elements |
|---|---|---|
| Signature elaboration | Clause params (L->R) -> Ordinary params (L->R) -> Result & contracts | Visibility of type/value bindings in domains and contracts |
| Call-site explicit evaluation | Source order (L->R), regardless of named-argument permutation | Side effects, panics/errors, early exits of explicit arguments |
| Call-site default completion | Declaration order (L->R), skipping explicitly supplied slots | Default expressions referencing earlier explicit or default bindings |

#### Definition-Side Checking Without Speculative Instantiation

Flurry checks every generic or staged definition against the contracts declared in its interface **without requiring concrete instantiation inputs**:

- Permitted operations on an unknown type parameter `T` must be justified by explicit type requirements (trait bounds such as `T :- Copy` or `requires T :- Add`).
- Permitted memory accesses, indexing, and arithmetic conditions on unknown runtime values must be justified by program contracts (such as `requires n > 0usize` or `outcomes`).
- Neither class of requirement may be bypassed on the grounds that "a specific instantiation might happen to succeed." A body that uses an unguaranteed operation is rejected when checking the definition, even if the function is never called.

~~~flurry
-- Rejected at definition time: `value` is referenced before it is declared.
-- fn bad_order(first: defer Second(second), second: bool) -> bool { second }

-- Rejected at definition time: `T` has no `Copy` bound, so duplicating `x`
-- fails even if callers only ever pass `u32`.
fn bad_dup(x: T) -> Tuple<T, T> where T {
    (x, x)
}
~~~

---

### Bare Identifiers and Trait Bounds

A bare identifier `id` (without `: TypeExpr`) has no single universal meaning across the entire grammar; instead, its interpretation is determined deterministically by its declaration context:

| Declaration Context | Bare Identifier `id` Expands To | Notes |
|---|---|---|
| Lambda parameter (`\|x\| ...`) | Inferred parameter type | Type checked from contextual expected type and usage inside the body |
| `typealias` / `newtype` type clause (`where T`) | `T: Type` | Shorthand for a `Type`-kinded clause parameter |
| Function / struct / enum / trait clause (`where T`) | `T: Type` | Shorthand for a `Type`-kinded clause parameter |
| Normal-form head parameter (`pure comptime fn F<T>`) | `T: Type` | Shorthand for a `Type`-kinded parameter in the head |
| `MemoryEffect`-returning predicate (`predicate p(x) -> MemoryEffect`) | `quote x: lift Any` | Captures runtime access location as a quoted symbol without reading memory |
| Ordinary predicate (`predicate p(x: u32) -> bool` / default `bool`) | **Not** auto-quoted | Ordinary predicates default to returning `bool` and require normal typing (no implicit `quote`) |

#### Trait-Bound Shorthand (`:-`)

In a `where` clause, `T :- A + B` is a syntactic shorthand that simultaneously introduces the type clause parameter `T: Type` and attaches positive trait requirements:

~~~flurry
-- Shorthand form:
fn show(value: *T) where T :- Display + Hash { ... }

-- Exact desugared equivalent:
fn show(value: *T) where T: Type, requires T :- Display + Hash { ... }
~~~

Two strict boundaries govern this shorthand:

1. **Positive requirements only**: `T :- A + B` combines positive trait bounds with `+`. Negative requirements (asserting that a type does *not* implement a trait) must be written explicitly in a `requires` clause; the `:-` shorthand syntax is not extended for negation.
2. **No runtime parameter creation**: Writing `T :- A + B` declares one compile-time type clause parameter `T` and its trait evidence; it does not add runtime arguments to the ordinary parameter list.

~~~flurry
-- Valid: negative trait bound written explicitly in `requires`.
fn only_non_copy(value: T) -> T
where T, requires not (T :- Copy)
{
    value
}

-- Valid: ordinary predicate returns `bool` by default; `x` is NOT implicitly quoted.
predicate is_positive(x: i32) {
    x > 0
}
~~~

---

### Value Clauses on Ordinary Functions

Ordinary runtime functions are not limited to `Type` clauses—they may also declare **value parameters** in their `where` clauses. Value clauses participate in instance selection and dependent typing while keeping the ordinary runtime parameter list clean.

#### Declaring, Inferring, and Selecting Value Clauses

A value clause parameter selects a concrete function instance without adding a runtime argument slot to the ordinary parameter list. Instance identity preserves both the declaration and the complete set of clause inputs; references to the value parameter inside the function body are substituted for that specific instance.

~~~flurry
struct Flag where enabled: bool {}

fn enabled(value: Flag<flag>) -> bool
where flag: bool, .fallback: bool = flag
{
    fallback
}

fn fixed() -> bool where flag: bool { flag }

fn run() -> bool {
    let off: fn() -> bool = fixed<false>;
    enabled(Flag<true>{}) and fixed<true>() and not off()
}
~~~

Key semantic rules demonstrated here:

1. **Deduction vs. explicit instantiation**:
   - In `enabled(Flag<true>{})`, the ordinary argument has type `Flag<true>`, which uniquely determines the clause parameter `flag = true`. Once `flag` is known, the optional dependent default `.fallback: bool = flag` evaluates to `true`.
   - In `fixed<true>()` and `let off: fn() -> bool = fixed<false>`, there is no ordinary argument from which `flag` could be inferred, so the caller explicitly supplies the value clause in angle brackets.
2. **Instance identity separation**:
   - Distinct boolean values, integers, or nominal struct values supplied to a value clause are never treated as `Type` values, and two instances with different value-clause inputs are **never merged**, even when their resulting runtime function signatures (such as `fn() -> bool` for `fixed<true>` and `fixed<false>`) are identical.
3. **Nested-call partial type contexts**:
   - During bidirectional type checking of nested calls, a partial type context explicitly distinguishes an unknown `Type` variable from an unknown value index.
   - For instance, if an outer call expects `Flag<flag>` (where `flag` is an unknown `bool` value index) and an inner generic call returns `Flag<true>`, the checker resolves the inner result type first and then unifies the value index to determine `flag = true`.
4. **Generic algebraic effect operations**:
   - Generic effect requests preserve the exact same value-index distinction. Operations such as `echo<Flag<true>>` and `echo<Flag<false>>` are **distinct operation instances** that each require a matching handler. The enclosing function's allowed effect row is never consulted to guess or disambiguate which value-indexed effect instance was intended.
5. **Trait bounds depending on earlier value clauses**:
   - Later trait bounds in the same `where` clause may reference earlier value parameters—for example:
     `where flag: bool, T :- Read<Config { enabled: flag }>`
   - Call-site checking verifies both that the supplied value inhabits its declared domain and that the resulting instantiated trait bound holds. Either a domain mismatch or an unsatisfied bound rejects instantiation.
   - Value clauses compose freely with `Type` clauses and support optional inputs (`.name: Domain = default`) with dependent defaults.

~~~flurry
struct Config {
    enabled: bool,
}

trait Read where cfg: Config {
    fn read_value(*self) -> bool;
}

-- Valid: trait bound references earlier value clause `flag` inside a nominal struct value.
fn read_if_capable(item: *T) -> bool
where flag: bool, T :- Read<Config { enabled: flag }>
{
    item.read_value()
}
~~~

#### Bound `meta.List<Type>` Value Clauses and `defer` Signatures

A bound `meta.List<Type>` value can be passed as a single value-clause input to both `comptime fn` and ordinary runtime functions:

~~~flurry
comptime fn First() -> Type where Es: meta.List<Type> { Es[0] }
comptime fn Defaulted() -> Type where .Es: meta.List<Type> = [bool] { Es[0] }

fn example() -> bool {
    let first: First<[bool, u8]>() = true;
    let fallback: Defaulted<>() = true;
    first and fallback
}
~~~

Observe the exact mechanics of this pattern:

- `Es` is **one complete type-list value**, not a sequence of separate clause parameters.
- Angle brackets (`<[bool, u8]>`, `<>`) supply the clause inputs first; the trailing `()` invokes the `comptime fn` body to compute the result type. This ordinary invocation does not unfold any normal-form heads.
- Optional type-list defaults can be overridden explicitly via `.Es = [...]`.
- Every element of the list must inhabit `Type`, every index operation (`Es[0]`) must be in bounds, and the input domain is verified against the actual bound `meta.List` declaration identity—a user type with the same spelling or an identical function body cannot masquerade as `meta.List`.

When a runtime function's signature needs to inspect the elements of a list clause (such as indexing `Es[0]`), that type computation cannot finish while `Es` is still abstract at declaration time. The signature explicitly marks the dependent computation with `defer`:

~~~flurry
fn identity(value: defer First<Es>()) -> defer First<Es>()
where Es: meta.List<Type>
{
    value
}

fn example_instances() -> bool {
    let flag = identity<[bool]>(true);
    let byte = identity<[u8]>(42);
    flag and byte == 42
}
~~~

The rules governing `defer` on signatures are precise:

1. **Declaration-side visibility vs. deferred inspection**: At declaration time, `Es`'s identity is sufficient to forward `Es` as a whole list, but not to read its not-yet-supplied first element `Es[0]`. Marking `defer First<Es>()` suspends the type calculation until a call site supplies `Es`, at which point the signature is formed and the ordinary argument `value` is checked against it.
2. **Invalid instantiation rejection**: Supplying an empty list (`identity<[]>(true)`) fails during deferred signature computation (out-of-bounds index), and supplying a mismatched ordinary argument (`identity<[bool]>(42)`) is rejected after the signature resolves to `fn(bool) -> bool`.
3. **No automatic deferral for constant expressions**: A constant type computation that does **not** reference any unobtained clause or parameter value completes immediately during declaration checking—merely appearing inside a generic scope does not defer it automatically.

#### Forming Function Values, Preserving Contracts, and Value-Forwarding Factories

When explicit clause inputs are sufficient to complete an open signature, a caller may take the instantiated function directly as a first-class function value without calling it:

~~~flurry
fn apply(callback: fn(bool) -> bool) -> bool { callback(true) }

fn example_callback() -> bool {
    let callback: fn(bool) -> bool = identity<[bool]>;
    apply(callback)
}
~~~

Forming this function value completes the signature and checks the corresponding instantiated body; afterward, the value can be stored, forwarded, or captured like any other function value:

- **Distinct domains**: Each list instance keeps its own parameter and return domains; `identity<[u8]>` has type `fn(u8) -> u8` and cannot be assigned to `fn(bool) -> bool`.
- **Contract and `unsafe` preservation**: Any `unsafe` marker and program contracts remain attached to the instantiated function. Because plain function types (`fn(...) -> ...`) do not yet carry arbitrary program preconditions, an instance carrying a precondition such as `requires gate` **cannot** convert to a precondition-free `fn(...) -> ...`—even if the very next call site appears to pass valid arguments. Direct calls continue to check preconditions normally.
- **Current implementation boundary**: Function-value formation is connected when clause inputs are fully determined by explicit arguments, already-determined signature portions, and defaults, and all ordinary parameters are runtime. Open signatures that still depend on ordinary `comptime` arguments, as well as converting `optional` or `implicit` ordinary parameter protocols into plain function values, are not yet supported and must not be assumed complete.

~~~flurry
fn guarded_id(value: defer First<Es>(), gate: bool) -> defer First<Es>()
where Es: meta.List<Type>, requires gate
{
    value
}

-- Valid: direct call checks `requires gate` at the call site.
fn valid_direct_call() -> bool {
    guarded_id<[bool]>(true, true)
}

-- Rejected: plain `fn(bool, bool) -> bool` cannot carry `requires gate`,
-- so erasing the precondition by forming a plain function value is forbidden.
-- fn rejected_erasure() -> fn(bool, bool) -> bool {
--     guarded_id<[bool]>
-- }
~~~

Generic factories can return contract-preserving function values while forwarding outer `Type` captures—for example, `fn factory() -> fn(T) -> T where T { identity<[T]> }`. The outer `Type` capture travels with each concrete factory instance; at a call such as `factory<bool>()(true)`, the callee expression evaluates first and the ordinary arguments then evaluate once each in source order:

~~~flurry
fn factory() -> fn(T) -> T where T {
    identity<[T]>
}

fn use_type_factory() -> bool {
    -- `factory<bool>()` evaluates first to produce `fn(bool) -> bool`,
    -- then `true` evaluates once and is passed to the returned callback.
    factory<bool>()(true)
}
~~~

Factories may also capture and forward outer `where`-declared **value** parameters:

~~~flurry
fn choose(value: defer First<Es>(), state: *bool) -> defer First<Es>()
where Es: meta.List<Type>, flag: bool
{
    state.* = flag;
    value
}

fn value_factory() -> fn(bool, *bool) -> bool where flag: bool {
    choose<[bool], flag>
}

fn use_factories() -> bool {
    var state = false;
    let yes = value_factory<true>();
    let no = value_factory<false>();
    let a = yes(true, state.ref);
    assumes state;
    let b = no(true, state.ref);
    a and b and not state
}
~~~

Here `flag` is a `where`-declared clause value—this does **not** promote an ordinary runtime local variable to compile time. Distinct value parameters (`true` vs. `false`, as well as integer domains such as `u8`) produce strictly distinct function instances; the state pointer access is verified through the normal `Copy`/`Drop` and memory protocols.

#### Default-Completed Function Values and Partial-Signature Inference

When optional clause defaults alone suffice to complete an instance, a bare function name (without angle brackets) can form a function value directly:

~~~flurry
fn defaulted(value: defer First<Es>()) -> defer First<Es>()
where .Es: meta.List<Type> = [bool] { value }

fn example_defaulted_callback() -> bool {
    let inferred = defaulted;
    let annotated: fn(bool) -> bool = defaulted;
    let byte: fn(u8) -> u8 = defaulted<.Es = [u8]>;
    inferred(true) and annotated(true) and byte(42) == 42
}
~~~

Rules for default-completed function values:

1. Missing optional clauses are filled using the standard default-clause rules before forming the open signature and checking against any contextual expected function type.
2. **No speculative default rewriting**: If the contextual function type disagrees with the signature produced by the defaults (for example, `let wrong: fn(u8) -> u8 = defaulted;`), the conversion is **rejected**; the compiler never rewrites the default `[bool]` to `[u8]` to satisfy context.
3. **Default skipping vs. error propagation**: Supplying `.Es = [u8]` explicitly skips evaluating the default expression for `Es`. When omitted, any failure inside the default computation propagates normally.
4. **Protocol preservation**: This mechanism never strips `optional` or `implicit` calling protocols from ordinary parameters.

When part of an open signature is already concrete (not deferred), the compiler can infer clause parameters from that concrete portion first and then compute dependent defaults to complete the deferred portion:

~~~flurry
fn forward(value: T) -> defer First<Es>()
where T, .Es: meta.List<Type> = [T] { value }

fn reverse(value: defer First<Es>()) -> T
where T, .Es: meta.List<Type> = [T] { value }

fn example_context() -> bool {
    let from_parameter: fn(bool) -> bool = forward;
    let from_result: fn(u8) -> u8 = reverse;
    from_parameter(true) and from_result(42) == 42
}
~~~

- In `forward`, the parameter type `T` is concrete, so the contextual type `fn(bool) -> bool` infers `T = bool`; the dependent default `.Es = [T]` then evaluates to `[bool]`, completing the deferred return type `First<[bool]>() = bool`.
- In `reverse`, the return type `T` is concrete, so `fn(u8) -> u8` infers `T = u8`; `.Es = [u8]` then completes the deferred parameter type `u8`.
- **Non-invertibility of `defer`**: An unfinished `defer` annotation itself contributes **no** inference constraints. Once all clauses are determined and the full signature is formed, the entire signature is verified against the context. Consequently, the compiler never attempts to invert `First<Es>() == bool` to guess `Es`, nor can a mismatched expected type bypass the final signature check.

#### Methods with Value Clauses, Argument-Pack Unpacking, and Mixed `comptime` Parameters

Methods declared inside a parameterized type preserve all enclosing instance captures; explicit clause arguments supplied on the method fill only the method's own clause slots. Enclosing captures may also appear in the method's value-parameter domains and default expressions:

~~~flurry
struct Host where T {
    pub fn pick() -> T where value: T { value }
}

fn run() -> bool {
    let off: fn() -> bool = Host<bool>.pick<false>;
    Host<bool>.pick<true>() and not off()
}
~~~

Because `Host<bool>` already fixes `T = bool`, the domain of `pick`'s `value` clause is `bool`; `Host<bool>.pick<'x'>()` is rejected. Similarly, if an enclosing type captures `enabled: bool` and a method declares `.fallback: bool = enabled`, omitting `.fallback` defaults to the enclosing instance's captured value of `enabled`.

Unpacking ordinary runtime argument packs (`...expr`) also participates in value-clause inference, including packs returned dynamically by functions:

~~~flurry
struct Flag where enabled: bool {}

fn packet(value: Flag<flag>) -> Tuple<Flag<flag>, bool>
where flag: bool { (value, true) }

fn read(value: Flag<flag>, tail: bool) -> bool
where flag: bool { flag and tail }

fn run() -> bool {
    read(...packet(Flag<true>{}))
        and not read(...packet(Flag<false>{}))
}
~~~

Here `read` deduces `flag` purely from the **type identity** of the tuple's elements (`Flag<true>` or `Flag<false>`), never by inspecting runtime object contents to select an instance. If two elements of the unpacked arguments impose contradictory constraints on the same clause variable (e.g., one forces `flag = true` and another forces `flag = false`), the call is rejected.

Value clauses also combine smoothly with ordinary `comptime` parameters in the same signature. Each keeps its own position and role: clause parameters are deduced from type identities (or supplied in `<...>`), while ordinary `comptime` parameters are passed in the ordinary argument list `(...)`, completing any signature parts that depend on them during instantiation:

~~~flurry
struct Flag where enabled: bool {}

fn read(comptime T: Type, value: Flag<flag>, result: T) -> Tuple<T, bool>
where flag: bool, .fallback: bool = flag
{
    (result, fallback)
}

fn run() -> bool {
    let (value, enabled) = read(bool, Flag<true>{}, true);
    value and enabled
}
~~~

In this call, the return type `Tuple<T, bool>` depends on the ordinary `comptime` parameter `T = bool`, while `.fallback` waits for `flag = true` to be deduced from `Flag<true>{}` before computing its default. Passing `read(bool, Flag<true>{}, 'x')` is rejected because `'x'` does not match `T = bool`.

The exact same rules govern methods:

1. Enclosing type captures are fixed first;
2. The method's own value clauses are deduced from the ordinary argument types;
3. Method argument packs may be produced by function calls—in receiver calls, the receiver evaluates first, followed by the argument pack in source order, with the pack evaluated **exactly once**;
4. Before argument routing completes and yields the values of ordinary `comptime` parameters, types depending on those ordinary `comptime` parameters are not misclassified as independent clause variables; they are substituted and checked once routing delivers the `comptime` arguments.

#### Trait Methods with Value Clauses and Optional Defaults

Trait methods may declare value clauses just like inherent methods. An `impl` must maintain declaration-domain compatibility with the trait interface. Parameter names may be alpha-renamed in the `impl`, and subsequent dependent domains are compared after substituting corresponding bindings:

~~~flurry
trait Pick {
    fn pick(self, value: T) -> T where T, tag: T;
}

struct Host {}
impl Pick for Host {
    fn pick(self, value: U) -> U where U, marker: U { value }
}

fn run() -> bool {
    Host{}.as(Pick).pick<bool, true>(true)
}
~~~

Under the renaming `T <-> U`, `tag: T` and `marker: U` have identical domains. Even when a value clause never appears in any ordinary parameter type or return type, its declared domain remains part of the trait's interface contract: if the trait declares `where flag: bool`, an implementation cannot substitute a character value parameter `where flag: char`:

~~~flurry
trait Flagged {
    fn probe(self) -> bool where flag: bool;
}

struct BadHost {}

-- Rejected: even though `flag` does not appear in `(self) -> bool`,
-- changing its declared value-clause domain from `bool` to `char`
-- violates the trait interface contract.
-- impl Flagged for BadHost {
--     fn probe(self) -> bool where flag: char { true }
-- }
~~~

When a trait method declares an **optional** value clause, the default expression is evaluated at the **interface call site** according to the trait's declaration, and the resulting complete clause input is passed to the selected implementation:

~~~flurry
trait Read {
    fn read(self) -> bool where .flag: bool = true;
}

struct Host {}
impl Read for Host {
    fn read(self) -> bool where .flag: bool = false { flag }
}

fn run() -> bool {
    Host{}.as(Read).read()
        and not Host{}.as(Read).read<.flag = false>()
}
~~~

In `Host{}.as(Read).read()`, the call goes through the `Read` interface, which fills `.flag = true` and forwards `true` to `Host`'s implementation—the implementation does **not** re-evaluate its own `.flag = false` default. When a call invokes a trait's default method body, interface captures and value-clause inputs are preserved together; `comptime` trait methods follow the exact same rule.

---

### Unpacking Positional Clause Inputs

Compile-time clause arguments (`<...>`) support positional unpacking (`...packet`), named optional overrides (`.name = value`), type-list literals (`[T, U]`), and variadic type-list collection (`...Es: meta.List<Type>`). All of these follow a unified evaluation and routing plan.

#### Tuple Unpacking into Clause Slots

A positional clause argument list may unpack a tuple of `Type` values using `...packet`:

- **Slot routing**: Positional inputs fill required positional clause slots in declaration order and skip over optional clause slots (`.name: Domain = default`).
- **Named overrides**: `.name = value` explicitly supplies and overrides the corresponding optional clause slot (skipping its default expression).
- **Evaluation order**: Explicit inputs (positional, unpacked, and named) are evaluated first in **source order**, each exactly once; omitted optional defaults are then computed in **declaration order**, reusing already-obtained bindings.
- **Empty-pack execution**: Even when a pack produces an empty tuple (contributing zero positional arguments), its producer expression **must still execute** once at its source position so that any compile-time effects, diagnostics, or contract failures occur deterministically.

~~~flurry
struct Pair where A, .B: Type = A {
    first: A,
    second: B,
}

comptime fn packet(T: Type) -> Tuple<Type> { (T,) }

comptime fn Build(T: Type) -> Type {
    Pair<...packet(T)>
}

typealias Flags = Build(bool);

fn run() -> bool {
    let pair: Flags = Pair<...(bool,)> { first: true, second: false };
    pair.first and not pair.second
}
~~~

In `Build(bool)`:
1. `packet(T)` executes exactly once, producing the 1-tuple `(bool,)`.
2. Its single element fills `A = bool`.
3. The omitted optional clause `.B: Type = A` reuses the already-bound `A`, resolving to `bool` without re-invoking `packet(T)`.

The same positional routing applies uniformly across `typealias`, `struct`, `enum`, `trait` arguments, and generic function or method instantiations. Unpacking into a normal-form head preserves the original head without executing its body.

Note an important distinction: a `Type`-value tuple (`Tuple<Type, ...>`) is a distinct type from `meta.List<Type>` (the variadic type-list collector used by `Tuple`'s normal-form head and user variadic heads). The compiler currently wires tuple unpacking along this path; custom user-defined unpacking protocols require separate wiring.

#### `meta.List<Type>` Literals and Complete Named Supply

In a context expecting `meta.List<Type>`, `[T, U]` constructs a type list and `[]` constructs an empty type list:

- Every element expression must yield a `Type` value and is evaluated **once in source order**.
- An early exit (such as `return` or error propagation) in an earlier element skips evaluation of all subsequent elements.
- Type lists are first-class compile-time values: they may be passed as parameters, returned as results, bound to `const` declarations, and indexed (`list[i]`).
- Constructing a type list does **not** unfold or execute the normal-form heads of any of its element types.

~~~flurry
comptime fn element_types(T: Type) -> meta.List<Type> {
    [T, bool]
}

comptime fn ProductOf(T: Type) -> Type {
    let elements: meta.List<Type> = element_types(T);
    Tuple<.Es = elements>
}
~~~

Here `Tuple<.Es = elements>` passes the entire `meta.List<Type>` directly via named assignment `.Es = elements`, avoiding an unnecessary unpack-and-recollect round trip while preserving `Tuple`'s normal-form head. A type list `[T, bool]` (`meta.List<Type>`) and a `Type`-value tuple `(T, bool)` (`Tuple<Type, Type>`) are strictly distinct types and are **not** interchangeable.

#### Normal-Form Heads with Fixed Prefixes, Variadic `meta.List<Type>` Tails, and Defaults

A normal-form head may combine a fixed prefix of type and dependent value parameters, optional default parameters, and a trailing variadic `meta.List<Type>` collector:

~~~flurry
pure comptime fn TaggedPack<T, value: T, ...Es: meta.List<Type>> -> Type { T }

typealias Packet = TaggedPack<...(u8, 9), .Es = [bool, u32]>;
~~~

When `.Es = ...` supplies the entire variadic collector:

- All positional inputs belong exclusively to the fixed prefix (`T`, `value: T`).
- For a literal prefix tuple `...(u8, 9)`, the compiler unpacks the literal syntactically first, allowing `T = u8` to provide the expected-type context for `9` (so `9` is typed as `u8`, not defaulted to `Integer`).
- Literal tuples and type lists are never conflated.
- Named inputs (`.Es = ...` or optional overrides) may appear before, between, or after prefix inputs; every argument still evaluates **once in source order**, and an early exit skips all subsequent inputs.
- Excess prefix items cannot spill into an already-supplied `Es`; duplicate supply of `.Es` and missing required fixed parameters are both rejected.

The same combination supports **computed** prefix packs alongside computed tails:

~~~flurry
comptime fn prefix() -> Tuple<Type, bool> { (bool, true) }
comptime fn tail() -> meta.List<Type> { [u32] }

comptime fn BuildPacket() -> Type {
    TaggedPack<.Es = tail(), ...prefix()>
}
~~~

Step-by-step evaluation of `TaggedPack<.Es = tail(), ...prefix()>`:

1. `tail()` evaluates first (source order), producing `[u32]`.
2. `prefix()` evaluates second and is destructured exactly once, producing `(bool, true)`.
3. The final arguments are stored in declaration order (`T = bool`, `value = true`, `Es = [u32]`) inside `TaggedPack`'s preserved normal-form head.
4. Fixed prefix packs never occupy `Es`'s slot. A computed empty prefix pack must still execute and cannot be elided.
5. If `prefix()` returns a `Type` incompatible with its value field (e.g., `(u8, true)`), dependent-parameter validation rejects delivery: a field already typed `bool` is never reinterpreted to satisfy another `Type`.
6. Identical calls inside `typealias` declarations follow the exact same compile-time input plan.

##### Combining Optional Defaults with Variadic Tails

Optional default parameters and a variadic `meta.List<Type>` tail compose cleanly. After explicit inputs complete in source order, omitted defaults reuse previously obtained bindings. Omitting the entire type-list tail represents **zero collected elements** (`[]`), not a missing required parameter:

~~~flurry
pure comptime fn CopiedPack<
    T,
    value: T,
    .copy: T = value,
    ...Es: meta.List<Type>,
> -> Type { T }

typealias EmptyTail = CopiedPack<...(bool, true)>;
typealias SuppliedTail = CopiedPack<...(bool, true), .Es = [u32]>;
~~~

- `EmptyTail` stores four inputs in its preserved head: `bool`, `true`, the defaulted `copy = true`, and the empty list `[]`.
- Computing `.copy`'s default reuses the already-obtained `value` binding without re-calling any pack producer; explicitly supplying `.copy = false` skips evaluating the default expression.

A head with defaults also supports **item-by-item tail collection** interleaved with named optional arguments:

- In `CopiedPack<bool, true, u8, .copy = false, u32>`, the collected tail `Es` is `[u8, u32]`, while `.copy = false` evaluates in source order *between* `u8` and `u32`.
- Each item is evaluated at its source position first, and the final list is assembled afterward; if any item exits early, subsequent items and defaults do not evaluate.
- Item-by-item tail collection **cannot** be mixed with complete named supply (`.Es = ...`) in the same application.

~~~flurry
-- Valid: interleaved item-by-item tail collection (`Es = [u8, u32]`)
-- with `.copy = false` evaluated between `u8` and `u32`.
typealias InterleavedTail = CopiedPack<bool, true, u8, .copy = false, u32>;

-- Rejected: cannot mix item-by-item tail items (`u8`) with complete named `.Es = [u32]`.
-- typealias BadMixedTail = CopiedPack<bool, true, u8, .Es = [u32]>;

-- Rejected: a `Type`-value tuple `...(u8, u32)` cannot replace a `meta.List<Type>` in the tail.
-- typealias BadTupleInTail = CopiedPack<bool, true, ...(u8, u32)>;
~~~

Once the fixed prefix positions are determined, `meta.List<Type>` values may also be unpacked directly among collected tail items:

~~~flurry
comptime fn more_types() -> meta.List<Type> { [u8, u32] }

comptime fn CollectedPacket() -> Type {
    CopiedPack<bool, true, ...more_types(), .copy = false, bool>
}
~~~

Here `Es` collects `[u8, u32, bool]`. Rules for variadic list unpacking and prefix/tail boundaries:

| Case | Behavior |
|---|---|
| `...empty_list_producer()` in tail | Producer executes once; contributes 0 elements; early exit skips remaining inputs |
| `...(T, U)` or `...()` in tail | **Rejected**: a `Type`-value tuple cannot substitute for `meta.List<Type>`, nor `...()` for `[]` |
| Computed prefix pack with **known** arity followed by tail items / `...list` | **Allowed**: fixed prefix/tail boundary is statically determined |
| Computed prefix pack with **unknown** arity followed by tail items | **Rejected**: compiler never guesses where the fixed prefix ends and the tail begins |
| Mixing item-by-item tail collection and `.Es = list` | **Rejected**: ambiguous double supply of the variadic collector |

##### Static Formation-Constraint Evidence Across Packs and Collections

Even when collected items or prefix pack elements flow through temporary bindings, statically known immutable `Type` elements retain their evidence for formation constraints:

1. A type list statically known to violate a `requires` constraint on the head is rejected immediately during elaboration.
2. Statically determinable elements of a fixed prefix pack preserve the same evidence and propagate it to dependent parameters and subsequent defaults—for example, if a pack visibly supplies `u8` and a `bool` value, the mismatch against `value: T` is diagnosed immediately.
3. If `T` genuinely depends on an unfinished call, verification is deferred to invocation checking rather than guessed.
4. A default `Type` parameter reusing an earlier known `Type` retains all formation constraints across pack destructuring.
5. Static observation never invokes producer functions prematurely and never deletes or alters the runtime/comptime evaluation plan.
6. The exact same input plan applies to normal-form heads **without** default parameters: whether an optional clause is declared never changes single-evaluation of packs, tail list collection, or preserved type identity. Purely fixed-prefix literal tuples undergo syntactic unpacking first; computed packs and generic typealiases follow the same rules while retaining uninstantiated `Type` identities in each input.

#### Mixed `Type`/Value Heads, Computed Tuples, No `Splice` Routing, and Expected-Type Propagation

Normal-form heads mixing `Type` and dependent value parameters support both literal tuple unpacking and computed tuple unpacking:

~~~flurry
pure comptime fn Tagged<T, value: T> -> Type { T }
typealias Seven = Tagged<...(u8, 7)>;
~~~

In `Tagged<...(u8, 7)>`, syntactic unpacking exposes `T = u8` before checking `7`, so `7` receives expected type `u8` (the built-in 8-bit unsigned integer type) rather than defaulting to `Integer`. After unpacking, value domains, dependent types, arity, and `requires` clauses are all checked; side-effecting elements evaluate once each, and early exit skips subsequent elements and defaults.

For a **computed** tuple pack:

~~~flurry
typealias Byte = u8;
comptime fn packet() -> Tuple<Type, Byte> { (Byte, 7) }
comptime fn BuildTag() -> Type { Tagged<...packet()> }
~~~

Here `packet()` already has concrete return type `Tuple<Type, Byte>`. Its elements are delivered positionally: after receiving the first `Type` value, the compiler still checks whether the second element (`Byte`) satisfies the dependent domain `value: T`. A `Byte` inside a computed pack is never silently reinterpreted to fit a different `T`. The input plan preserves pack production, destructuring, and delivery order; named arguments may appear before or after packs; trailing empty packs are never deleted; defaults reuse obtained bindings; and inside loops, each iteration freshly establishes and cleans up its binding set.

##### No Cross-Stage `Splice` Substitution for Clause Routing

The cross-stage `Splice` protocol for ordinary values does **not** perform clause positional routing. Even when `Splice` is bound in scope, a pack unpacked inside a type annotation or clause argument list evaluates entirely at comptime without requesting any runtime-to-comptime conversion.

##### Expected-Type Context Propagation into Pack Producers

When the arity of an unpacked pack is statically known, target parameter types propagate downward into the pack-producing expression:

~~~flurry
pure comptime fn PairTag<first: Byte, second: Byte> -> Type { bool }

comptime fn Choose(flag: bool) -> Type {
    PairTag<...if flag { (7, 8) } else { (9, 10) }>
}
~~~

Both branches of `if flag` receive expected tuple type `Tuple<Byte, Byte>`, so `7`, `8`, `9`, and `10` are each typed as `Byte`. The same context propagation applies to:

- `do { ... }` blocks and `match` expressions producing packs;
- Generic pack-producing functions whose type parameters can be inferred from the expected result type;
- Pure type-parameter entries: for example, `Pair<...packet()>` supplies `Tuple<Type, Type>` as the expected result type to a generic `packet()`, determining its return type uniformly across `struct`, `enum`, `typealias`, `trait`, and function/method instances.

~~~flurry
struct Pair where A, B {
    first: A,
    second: B,
}

comptime fn echo_pair_pack(pack: Tuple<T, U>) -> Tuple<T, U> where T, U {
    pack
}

comptime fn MakePairFromContext() -> Type {
    -- `Pair<...>` supplies expected result type `Tuple<Type, Type>` to `echo_pair_pack`,
    -- determining `T = Type` and `U = Type` before unpacking both elements.
    Pair<...echo_pair_pack((bool, u8))>
}
~~~

Boundaries of context propagation:

1. **Dependent undecided fields**: If one slot depends on a still-unknown `Type` parameter, that slot stays undecided while other known slots still receive their expected types; propagating known slots never constitutes proof for undecided dependencies.
2. **Multiple packs of unknown arity**: When multiple unpacked packs have unknown arity, the compiler does not arbitrarily partition target slots among them; callers must supply explicit return signatures or element types.
3. **No silent reinterpretation**: A pack already typed as `Tuple<Integer, Integer>` is never silently reinterpreted as `Tuple<Byte, Byte>`.
4. **Slot accounting**: Optional clause parameters never occupy positional unpack slots, and a method's already-fixed receiver type arguments never crowd the method's own unpack slots.
5. **Single evaluation & contract checking**: Every pack still evaluates exactly once, and expected-type propagation never bypasses checking the producer function's `requires` contracts.

---

### Quote Inputs

A `quote` parameter preserves a **runtime symbol and its binding environment** rather than evaluating the argument to a value:

- What a compile-time operation receives through a `quote` input is a structured **code or binding description**, never backdoor access to read runtime memory through the symbol.
- `quote` parameters are permitted in `comptime fn`, in `where` clauses (e.g., runtime-dependent allocator parameters such as `quote .allocator: lift *A = ...`), and on ordinary optional parameters.
- Inside a `quote fn`, contextual runtime inputs from the caller's scope are expressed with `implicit quote`.

| Quote Parameter Form | Where Used | What the Callee Receives |
|---|---|---|
| `quote x: lift T` | `comptime fn`, `where` clauses, predicates | Symbol identity and binding relation for a runtime value of type `T` (without reading runtime storage) |
| `quote .x: lift T = default_sym` | Optional `quote` parameters and runtime-dependent clauses | Optional quoted symbol with compile-time default symbol binding |
| `implicit quote x: lift T` | `quote fn` contextual interface | Caller-scope runtime binding correspondence automatically matched by context |

#### Type Erasure and Recovery Through `Any`/`any`

All quoted code values are compile-time values. Passing a quoted value through `Any` or `any` **cannot** erase or bypass its code kind (expression, statement, symbol binding, etc.), its contextual environment, its binding relations, or its stage restrictions:

- Before a quoted value recovered from `Any`/`any` may be spliced or used, the program must establish sufficient static evidence restoring its valid code interface and required context.
- A dynamic or unknown query result on `Any`/`any` never permits falling back to unchecked splicing.
- Quoted code interfaces are checked separately from the ordinary data `Splice` protocol; see [Quoting and Splicing](../comptime/quoting-and-splicing.md) for full details.

---

### Default Values and Purity

Flurry enforces distinct evaluation and termination policies for runtime versus compile-time default expressions:

| Aspect | Runtime Optional Defaults | Compile-Time Optional & Clause Defaults |
|---|---|---|
| Termination & effect policy | P3 purity plus finite completion under valid entry | Not automatically restricted to runtime P3 |
| Evaluation timing | Evaluated at runtime call site when omitted | Optional clause defaults execute directly during normalization (use `defer` when deferral is required) |
| Missing required result | Not applicable (runtime value produced at call) | **Error**: compiler never emits a runtime instance that "waits for runtime" to finish a missing required comptime result |
| Purity verification spec | [Runtime Purity](../resource-management/runtime-purity.md) | [Purity and Normal Form](../comptime/purity-and-normal-form.md) |

Because compile-time purity and runtime purity serve different semantic goals—deterministic type/instance identity and normalization at compile time versus bounded side effects and verification at runtime—their verification policies are defined and checked independently.

#### Practical Consequence: Normalization Timing vs. `defer`

When an optional clause default only depends on earlier already-known bindings (such as `.B: Type = A` in `struct Pair where A, .B: Type = A`), it executes directly during normalization. When a signature annotation depends on a computation that cannot be completed until a call supplies concrete inputs (such as indexing `Es[0]` in `First<Es>()`), the declaration uses explicit `defer` rather than hoping normalization will silently postpone it—and if a required compile-time input is absent or fails at compile time, compilation rejects the call instead of emitting a runtime stub to finish the missing compile-time work.

---

## Common Examples

### Type Parameters Select the Instance; Value Parameters Arrive Later

~~~flurry
fn identity(value: T) -> T
where T
{
    value
}

test {
    let number = identity(7u32);
    let flag = identity(true);
    println("{} {}", number, flag);
}
~~~

The two calls select two distinct instances: `identity<u32>` and `identity<bool>`. Notice that `T` carries no `Copy` bound, so `value` is transferred by move (`Once`). A short or trivial generic body never grants implicit copy permission for non-`Copy` types.

---

### Parameter Types Depend on Clauses; Result Depends on the Same Binding

~~~flurry
fn first(values: Array<T, n>) -> T
where T :- Copy,
    n: usize,
    requires n > 0usize
{
    values[0usize]
}

test {
    println("{}", first([7u32, 8u32, 9u32]));
    println("{}", first([true, false]));
}
~~~

Output: `7`, then `true`.

Here the array argument simultaneously provides inference sources for both the type clause `T` and the value clause `n: usize`. The two constraints solve completely separate verification obligations and cannot substitute for each other:

- `requires n > 0usize` proves index `0usize` is in bounds (program/bounds contract).
- `T :- Copy` proves reading element `0usize` out of `values` can legally deliver a `T` by value without leaving a partial hole in `values` (resource/ownership contract).

Calling `first([]: Array<u32, 0usize>)` is rejected because `n = 0usize` violates `requires n > 0usize`.

---

### Ordinary Function with a `comptime` Selector

~~~flurry
fn choose(comptime left_side: bool, left: u32, right: u32) -> u32 {
    inline if left_side {
        left
    } else {
        right
    }
}

fn produce(value: u32) -> u32 {
    println("{}", value);
    value
}

test {
    println("chosen {}", choose(true, produce(1), produce(2)));
}
~~~

Output, in exact order:
```text
1
2
chosen 1
```

Marking `left_side` as `comptime` selects which branch survives inside the specialized body of `choose(true, ...)`, eliminating the runtime branch and the `left_side` parameter slot. However, `choose` is still a strict ordinary runtime function, so **both** runtime arguments `produce(1)` and `produce(2)` evaluate once each in source order before entering the selected instance. To skip evaluating an unused argument expression altogether, a caller-site code-splicing construct (`quote` parameter / `quote fn`) is required instead.

---

### Compile-Time Optional Inputs Can Be Explicitly Overridden

~~~flurry
fn configured_choice(first: u32, second: u32, comptime .use_first: bool = true) -> u32 {
    inline if use_first {
        first
    } else {
        second
    }
}

test {
    println("{}", configured_choice(4, 9));
    println("{}", configured_choice(4, 9, .use_first = false));
}
~~~

Output: `4`, then `9`.

The first call uses the default `true` (instantiating `configured_choice` with `use_first = true`, equivalent to `configured_choice(4, 9, .use_first = true)`); the second call explicitly overrides `.use_first = false` (instantiating `configured_choice` with `use_first = false`). In neither call is `use_first` passed at runtime.

Passing a runtime variable into a `comptime` optional slot is rejected:

~~~flurry
-- Rejected: `use_first` is an ordinary runtime parameter of `invalid_choice`.
fn invalid_choice(use_first: bool) -> u32 {
    configured_choice(4, 9, .use_first = use_first)
}
~~~

To handle a choice that is only known at runtime, the author must make an explicit interface decision: parameterize the enclosing function with `comptime use_first: bool`, switch to an ordinary runtime `if` branch, or call `configured_choice` at a site where the boolean is genuinely known at compile time. Marking a parameter `comptime` never converts a future runtime input into a statically known value.

---

### Compile-Time Collection, Runtime Body Execution

~~~flurry
fn report_pair(
    first: u32,
    second: u32,
    comptime ...labels: Tuple<str, str>,
) {
    let (left_label, right_label) = labels;
    println("{}: {}, {}: {}", left_label, first, right_label, second);
}

test {
    report_pair(3, 8, "accepted", "total");
    report_pair(4, 9, .labels = ("accepted", "total"));
}
~~~

Output:
```text
accepted: 3, total: 8
accepted: 4, total: 9
```

In the first call, `"accepted"` and `"total"` are collected at compile time into the single `labels: Tuple<str, str>` specialization input, while `first`, `second`, and the `println` call execute at runtime. In the second call, `.labels = ("accepted", "total")` supplies the complete tuple directly without running element-by-element collection, while still enforcing the `comptime` stage requirement on the supplied tuple.

---

### `comptime` Calls with Open Signatures

A `comptime fn` may allow its own parameter types and return type to depend on earlier compile-time computations completed at the call site using `defer`:

~~~flurry
typealias Byte = u8;

comptime fn Selected(flag: bool) -> Type {
    if flag { bool } else { Byte }
}

comptime fn identity(flag: bool, value: defer Selected(flag))
    -> defer Selected(flag) {
    value
}

const FLAG = identity(true, true);
const NUMBER = identity(false, 7);
typealias FlagType = FLAG'type;
typealias NumberType = NUMBER'type;

fn flag() -> FlagType { true }
fn number() -> NumberType { 7 }
~~~

#### Core Rules for Open-Signature `comptime` Calls

1. **Separate cached signatures**: The two calls instantiate `identity(true, ...)` with signature `(bool, bool) -> bool` and `identity(false, ...)` with signature `(bool, Byte) -> Byte`. The instance cache never merges their signatures.
2. **Stage preservation and dependency tracking**: Generated instances remain in the `comptime` stage and execute via required invocation. Calls between generated open-signature instances are collected as evaluation dependencies.
3. **Eager rejection of runtime calls**: Calling a runtime function inside `identity`'s body is rejected at declaration check time—an unfinished deferred result domain never postpones or bypasses stage verification.
4. **Cross-stage `Splice` still required**: Using `FLAG` or a direct `identity(...)` result as a **runtime** value still requires a bound `Splice` protocol. Obtaining a concrete value or type at comptime does not grant a cross-stage conversion exemption. By contrast, a `Type` result continues directly into type formation.
5. **Normal-form preservation**: Open-signature resolution never unfolds normal-form heads and never changes the identity rules of `Identity<T>`.

#### Implementation Coverage, Argument Ordering, and Default Chains

The compiler currently connects call-site domain formation from concrete compile-time inputs—covering ordinary parameters of `comptime fn` (without requiring redundant `comptime` keywords), explicit type clauses, computed unpack packs, and `Splice` delivery—under the following precise ordering rules:

1. **Ordinary parameter class preserved**: Ordinary parameters of a `comptime fn` retain their ordinary parameter classification while signature computation captures their compile-time values.
2. **Source-order preparation before dependent inputs**: Arguments preceding a dependent input are evaluated in source order; omitted defaults are evaluated after explicit inputs.
3. **Transitive default dependencies**: When a needed default expression references an earlier optional parameter, dependencies are collected transitively along the default chain. Explicitly overriding an optional parameter truncates that parameter's default dependency.
4. **Cross-parameter default visibility**: Explicit `comptime` default parameters inside a `comptime fn` may read earlier ordinary parameters.
5. **No skipping of earlier omitted defaults**: When signature formation requires a later default parameter, any earlier omitted default parameter **must still execute first** even if its value is unused by type formation. Contract failures or divergence in that earlier default still affect the call and cannot be elided or postponed by dependency filtering.
6. **Comptime default policy**: Ordinary `comptime` parameter defaults follow the compile-time evaluation policy rather than runtime P3 restrictions.
7. **Interleaved collection and named inputs**: Once the collection domain is formed, interleaved positional collection items and named arguments are prepared in source order and assembled into a collection preserving its original type identity (an empty collection yields an empty tuple).
8. **Current implementation boundaries**: Cases where a collection element's domain depends on a not-yet-obtained later input, other unobtained dependent inputs, and `pure` definitions with pending domains (which require unrepresented definition-side behavioral evidence) still have unwired recovery cases. These are compiler implementation limits—users are never required to add extra `comptime` keywords as a workaround for language-defined staging semantics.

~~~flurry
comptime fn must_hold(ok: bool) -> bool
where requires ok
{
    ok
}

comptime fn guarded_defaults(
    .check: bool = must_hold(false),
    .flag: bool = true,
    .value: defer Selected(flag) = true,
) -> defer Selected(flag) {
    let _ = check;
    value
}

-- Valid: explicitly overriding `.check = true` truncates `.check`'s default
-- expression, so `must_hold(false)` never executes.
const OK_OVERRIDE = guarded_defaults(.check = true);

-- Rejected: even though `.check` is NOT referenced by `Selected(flag)`,
-- `.check` precedes `.flag` in declaration order; omitting `.check` MUST still
-- execute `must_hold(false)` first, and its contract failure rejects the call.
-- const FAIL_EARLIER_DEFAULT = guarded_defaults();
~~~

| Open-Signature Preparation Case | Evaluation / Checking Behavior |
|---|---|
| Explicit args before a dependent `defer` input | Evaluated strictly in source order before forming the dependent domain |
| Omitted default `A` precedes signature-needed omitted default `B` | `A` executes first in declaration order; failures or divergence in `A` abort the call |
| Explicit override `.A = v` on parameter `A` | Skips `A`'s default expression and truncates transitive dependencies of `A`'s default |
| Delivery-only aggregate/collection with no symbolic representation | Continues ordinary delivery (reusing delivered value for later defaults) |
| Budget exhaustion, type error, or scope error during preparation | Always rejected immediately—never falls through to ordinary delivery |
| Aggregate itself demanded by type computation | Requires a valid symbolic representation |

#### Interleaved Collection Across an Explicit Optional Parameter

Continuing with `Selected` above, a variadic collection can span across an explicit named optional parameter:

~~~flurry
comptime fn both(.flag: bool = true, ...values: Tuple<bool, bool>)
    -> defer Selected(flag) {
    let (first, second) = values;
    first and second
}

const BOTH = both(true, .flag = true, false);
~~~

Evaluation proceeds in exact source order:
1. First collected element (`true`);
2. Explicit named optional `.flag = true`;
3. Second collected element (`false`);
4. Assembly of `values = (true, false)` and evaluation of the deferred return domain `Selected(true) = bool`.

If those literals are replaced with function calls, the exact same order holds: a failure in the first element cannot be preempted by evaluation of `.flag` or the second element. Passing `.flag = false` sets the return domain to `Byte`, which conflicts with the body's `bool` result and rejects that instance.

#### Ordinary `Type` Parameters in Deferred Domains

An ordinary `Type` parameter of a `comptime fn` can form deferred parameter and return domains directly without an extra `comptime` annotation:

~~~flurry
comptime fn identity_type(T: Type, value: defer T) -> defer T {
    value
}

const DIRECT = identity_type(bool, true);
const PACKED = identity_type(...do { (bool, true) });

comptime fn relay(T: Type, U: defer T, value: defer U) -> defer U {
    value
}

const RELAYED = relay(Type, bool, true);
~~~

In `relay(Type, bool, true)`:
1. `T = Type` completes `U`'s deferred domain (`U: Type`).
2. `U = bool` is checked to inhabit `Type`, completing `value`'s domain and the return domain (`bool`).
3. `relay(bool, true, true)` is rejected because `U` receives a `bool` value (`true`), which cannot serve as the domain of `value: defer U`.

Here `T` and `U` preserve ordinary parameter ABI classification while type formation explicitly waits for their input values; ordinary parameters are neither silently rewritten into type clauses nor allowed to unfold normal-form heads.

#### Deferred Function-Type Structures

Ordinary `Type` inputs may appear inside deferred function-type structures (as well as nested function types and pointer components):

~~~flurry
comptime fn keep_callback(T: Type, callback: defer fn(T) -> T)
    -> defer fn(T) -> T {
    callback
}

fn identity_bool(value: bool) -> bool { value }
const CALLBACK = keep_callback(bool, identity_bool);
typealias Callback = CALLBACK'type;

fn apply(callback: Callback) -> bool { callback(true) }
~~~

Declaration checking verifies that every component inside `fn(T) -> T` yields a `Type`. At the call site, once `T = bool` is obtained, the concrete function domain `fn(bool) -> bool` is formed. If a preceding `Type` parameter's own domain is still pending, nested function-type and pointer components wait for it as well. Reconstructing the function-type structure does **not** invoke the runtime `callback` passed as a value, and passing a callback with an incompatible signature is rejected. (This mechanism does not imply that arbitrary generic applications and every type constructor are already wired.)

#### Generic Inference, Function Values, Aggregates, and Trait Method Values

Deferred domains formed from ordinary `Type` inputs can feed generic clause inference in the same signature:

~~~flurry
comptime fn keep_inferred(U: Type, callback: defer fn(U) -> T)
    -> defer fn(U) -> T where T {
    callback
}

const INFERRED = keep_inferred(bool, identity_bool);
~~~

Step-by-step resolution:
1. Obtain `U = bool`, forming `callback`'s parameter type `bool`.
2. Infer `T = bool` from `identity_bool`'s return type (`fn(bool) -> bool`).
3. If passed a function `fn(bool) -> Byte`, `T` is inferred as `Byte` and the two instance signatures remain distinct.

Detailed rules governing inference preparation and value delivery in open signatures:

- **Source order and unresolved clauses**: Explicit inputs prepared during inference follow strict source order. A parameter domain still containing an unsolved clause variable is **not** forced as a concrete expected type onto its argument; instead, inference completes from independent already-formed domains first before preparing defaults.
- **Function declarations and comptime-produced function values**: A reference to a function declaration passed as an ordinary argument is already a value and is preserved verbatim. Function-typed prefix arguments may also be produced by `comptime` calls (including specialized generic function instances), delivered through constant-value reconstruction. Contract failures during production precede any subsequent default computations.
- **Delivery-only collections and aggregates**: Positional collections may mix scalars and function values while preserving source-order interleaving with named arguments. Collections used strictly for value delivery (not type computation) are permitted even without a full symbolic representation; subsequent default dependencies reuse the already-delivered value rather than re-running its producer. The same holds for ordinary aggregates such as `Tuple<bool, fn(bool) -> bool>` or a `struct` with callback fields: the aggregate completes production and preserves function identities before preparing subsequent `Type` defaults.
- **Exact scope of the symbolic exemption**: **Only** the absence of a symbolic representation permits falling through to ordinary value delivery. Execution budget exhaustion, type errors, and scope errors are always rejected immediately. If an aggregate itself is demanded by a type computation, a valid symbolic representation is still strictly required.
- **Mixed computed unpack packs**: A computed pack may contain both `Type` inputs and ordinary function values. The compiler evaluates and reconstructs the entire pack once; only fields actually read by signature computation are converted into symbols, while function fields retain their exact function identity for runtime or comptime calls.
- **IIR prepared application & recursive nominal/structural checks**: IIR prepared application allows complete function identities as ordinary fields, never unevaluated call expressions. Delivery checking recursively validates tuples and structural records (field types, arity, and record labels), with bound `Tuple` layout coming from trusted protocol metadata so nested structures never erase function identity. Nominal `struct` and `enum` delivery preserves nominal declarations and generic arguments and recursively validates fields; an `enum` variant is never lost because its payload contains a function. Nominal field layouts are checked during constant reconstruction, without unfolding type heads during delivery.
- **Trait method values**: A trait method value preserves the elaboration-selected trait interface, member, subject type, interface arguments, and method arguments; prepared delivery never re-runs name lookup. Default trait methods, generic trait methods, and supertrait methods accessed through a subtrait all obey this rule, with all instance types completed.
- **Current boundary**: If a function value itself participates in a type computation, the required normal-form symbolic representation is not yet connected, nor is general forward-dependency recovery.

#### Deferred Tuple Type Structures

Tuple type structures can similarly wait on ordinary `Type` inputs:

~~~flurry
comptime fn pair(T: Type, ...values: defer Tuple<T, T>) -> defer Tuple<T, T> {
    values
}

const PAIR = pair(bool, true, false);
typealias Pair = PAIR'type;
~~~

Declaration checking confirms each tuple element expression produces a `Type`; once `T = bool` arrives, the concrete domain `Tuple<bool, bool>` is formed. Nested structures such as `Tuple<U, Tuple<U, U>>` may also wait on an earlier dependent `U: defer T`. Under the bound `Tuple` protocol, the resulting type preserves `Tuple`'s normal-form head while its structural view governs layout and element validation; element types, arity, and non-`Type` inputs are each checked independently.

#### Delivering Trait Default Methods Through Computed Packs

A computed pack can deliver both a `Type` argument and an interface default method value to a runtime caller without prematurely executing the method:

~~~flurry
trait Mapper {
    fn action(value: bool) -> bool { not value }
}
struct Holder {}
impl Mapper for Holder {}

comptime fn packet() -> Tuple<Type, fn(bool) -> bool> {
    (bool, Holder.as(Mapper).action)
}

fn invoke(comptime T: Type, callback: fn(bool) -> bool) -> bool {
    callback(true)
}

fn run() -> bool { invoke(...packet()) }
~~~

`run()` returns `false`. Evaluating `packet()` at compile time resolves `T = bool` and binds `Holder.as(Mapper).action` without invoking `action`; `action` executes only when `callback(true)` runs at runtime.

#### Preserving Shared Capture Graphs for `comptime` Closures Across Packs

When a `comptime` closure is delivered through a computed pack to a `comptime` call, the compiler preserves its **shared capture graph**:

- If two fields of a pack reference the same `%{flag: bool} comptime fn() -> bool` closure, mutating `flag` in the first call is observed by the second call.
- If two outer closures share a single inner closure, that shared reference is preserved.
- Pack fields may wrap closures inside structs or tuples: preparing subsequent default parameters preserves the original pack field bindings rather than reconstructing each field into disconnected capture environments. Multi-level `Type` default preparation reuses the same pack without re-creating capture environments.
- **Stage boundary**: This mechanism delivers a **comptime value graph**—it does not convert a comptime lambda into a runtime closure, and any stage mismatch is still rejected. Passing such graphs into runtime staged preparation requires separate support and does not relax cross-stage capture rules.

---

### Functions Returning `Type` Values

A `comptime fn` that returns `Type` uses `PascalCase` naming by convention. Invoking it with parentheses `(...)` executes its body at compile time and yields the resulting `Type` value:

~~~flurry
pure comptime fn Identity(T: Type) -> Type {
    T
}

typealias Number = Identity(u32);

test {
    let number: Number = 9;
    println("{}", number);
}
~~~

Output: `9`.

Because `Identity(u32)` is an ordinary `comptime` function call (parenthesized), the compiler executes `Identity`'s body, obtains `u32`, and binds `Number` as a transparent alias to `u32`. Consequently, `let number: Number = 9` checks `9` directly against `u32`, and `Number` inherits every operation and trait implementation of `u32`.

---

### Normal Forms Preserve a Different Relation

A normal-form head definition uses angle brackets (`<...>`) instead of parentheses and establishes a completely different type-identity relation. The example below is independent of the ordinary `Identity(T: Type)` function above:

~~~flurry
pure comptime fn Identity<T> -> Type {
    T
}

typealias Number = Identity<u32>;

fn keep_number(value: Number) -> Number {
    value
}
~~~

Here `Number` refers to the unexpanded normal-form type `Identity<u32>`, and `keep_number` accepts and returns `Identity<u32>` as an opaque type identity:

- **No body unfolding**: Normalized IR never unfolds `Identity`'s body to equate `Identity<T>` with `T`.
- **No implicit inheritance of representation operations**: From this definition alone, one **cannot** initialize a `Number` with the integer literal `9` or apply `u32` arithmetic operators to it.
- **Parentheses and angle brackets are not interchangeable**: Swapping `Identity(u32)` and `Identity<u32>` changes the fundamental semantic meaning between *computing a result type* and *constructing a nominal-like normal-form type application*.

| Aspect | Ordinary `comptime fn` Call (`Identity(u32)`) | Normal-Form Head Application (`Identity<u32>`) |
|---|---|---|
| Definition form | `pure comptime fn Identity(T: Type) -> Type` | `pure comptime fn Identity<T> -> Type` |
| Body executed during type normalization? | Yes — reduces to `u32` | No — preserves head `Identity` and argument `u32` |
| Equal to `u32`? | Yes (`Number == u32`) | No (`Identity<u32> != u32`) |
| Accepts `let x: Number = 9`? | Yes | No (unless a dedicated construction protocol applies) |

#### Deferred Signatures with Normal-Form Applications

An ordinary `comptime` `Type` input may form a head-preserving normal-form application inside a `defer` signature:

~~~flurry
pure comptime fn Identity<T> -> Type { T }

fn identity(value: Identity<bool>) -> Identity<bool> { value }

comptime fn keep(
    T: Type,
    callback: defer fn(Identity<T>) -> Identity<T>,
) -> defer fn(Identity<T>) -> Identity<T> {
    callback
}

const CALLBACK = keep(bool, identity);
~~~

Declaration checking verifies that each argument to `Identity<...>` has domain `Type`. Once the call supplies `T = bool`, the deferred signature resolves to `fn(Identity<bool>) -> Identity<bool>` and verifies any constraints on the normal-form head. Passing a plain `fn(bool) -> bool` is still rejected because `Identity<bool>` is distinct from `bool`:

~~~flurry
fn plain_bool(value: bool) -> bool { value }

-- Rejected: `plain_bool` has type `fn(bool) -> bool`,
-- not `fn(Identity<bool>) -> Identity<bool>`.
-- const BAD = keep(bool, plain_bool);
~~~

#### All-`Type` Normal-Form Heads, Optional Chains, and Variadics in Deferred Signatures

The compiler supports deferred signatures containing normal-form applications whose parameters are all `Type`, including positional arguments, named optional clauses, and dependent default chains:

~~~flurry
pure comptime fn Pair<A, .U: Type = A, .V: Type = U> -> Type { A }
pure comptime fn Pack<A, ...Es: meta.List<Type>> -> Type { A }
comptime fn types(T: Type) -> meta.List<Type> { [T, bool] }

comptime fn accept_pair(
    T: Type,
    f1: defer fn(Pair<T>) -> Pair<T, .U = T>,
    f2: defer fn(Pair<.U = T, T>) -> Pair<T, .U = T, .V = T>,
) -> bool { true }

comptime fn accept_pack(
    T: Type,
    extra: meta.List<Type>,
    p1: defer fn(Pack<T>) -> Pack<T, bool, T>,
    p2: defer fn(Pack<...(T,), bool, T>) -> Pack<T, ...extra>,
    p3: defer fn(Pack<.Es = extra, T>) -> Pack<T, ...types(T)>,
    p4: defer fn(Pack<.Es = types(T), T>) -> Pack<T, bool, ...extra>,
) -> bool { true }
~~~

Exact validation rules across definition checking and call-site completion:

1. **Definition-side slot checking**: Duplicate argument names, unknown argument names, missing required arguments, and excess positional arguments are all rejected when checking the definition—they do not wait for a call site.
2. **Call-site default evaluation**: Omitted dependent defaults (such as `.U = A` and `.V = U`) are evaluated at the call site once `T` is obtained.
3. **Variadic `Type` tails**:
   - Fixed `Type` prefixes support literal prefix tuple unpacking (`Pack<...(T,), bool, T>`), while an empty tail forms `[]`.
   - Tuple unpacking cannot cross past the fixed prefix or substitute for a variadic `meta.List<Type>` tail.
   - Ordinary `comptime` `meta.List<Type>` parameters may supply the whole tail (`.Es = extra`) or unpack into it (`...extra`, `bool, ...extra`).
   - List literals (`[T]`, `[]`) are element-wise validated against the bound `meta.List<Type>` domain.
   - Mixing complete named supply (`.Es = ...`) with item-by-item tail collection is rejected, and a single `Type` value or a tuple cannot substitute for a `meta.List<Type>`.
4. **Resolved list producers**: Deferred signatures may call resolved `comptime` list-producing functions such as `types(T)` in `Pack<T, ...types(T)>` or `Pack<.Es = types(T), T>`. Definition checking validates parameter domains, return domain, and execution stage without calling the producer early; at the call site, once dependencies arrive, the producer executes and any contract failure propagates normally.
5. **Implementation boundary**: This support does not imply that arbitrary control-flow graphs or dynamic callees inside deferred signatures are universally supported.

#### Value-Indexed Normal-Form Heads and Dependent Value Domains in Deferred Signatures

Ordinary `comptime` values (not only `Type`s) can index normal-form heads inside deferred signatures—such as `Indexed<index: bool>` or `Indexed<index: u8>`:

~~~flurry
pure comptime fn Indexed<index: bool> -> Type { bool }
pure comptime fn ByteIndexed<index: u8> -> Type { u8 }
pure comptime fn MixedHead<T, flag: bool, .copy: bool = flag> -> Type { T }
pure comptime fn DependentHead<T, value: T, .copy: T = value> -> Type { T }

comptime fn keep_indexed(
    flag: bool,
    cb: defer fn(Indexed<flag>) -> Indexed<flag>,
) -> defer fn(Indexed<flag>) -> Indexed<flag> {
    cb
}
~~~

Key invariants for value-indexed and dependent deferred heads:

1. **Index identity separation**: At the call site, `Indexed<true>` and `Indexed<false>` (or `ByteIndexed<1>` and `ByteIndexed<2>`) form distinct types and are never merged simply because the head's body returns the same `Type`.
2. **Stage boundary**: Index arguments are checked against the head's declared domain; runtime values can never cross stages into type-level indices.
3. **Mixed `Type` and fixed-value heads**: Heads such as `MixedHead<T, flag: bool, .copy: bool = flag>` support named optional inputs and dependent value defaults uniformly.
4. **Dependent value domains (`<T, value: T, .copy: T = value>`)**:
   - At definition time, any already-known `Type` input is substituted into subsequent domains.
   - A domain that still depends on an ordinary `comptime` `Type` parameter retains its symbolic domain descriptor without fabricating a placeholder `Type` value.
   - At the call site, once `T` is obtained, `value` and `.copy` are checked strictly against the concrete substituted domain.
   - Consequently, `DependentHead<bool, value>` where `value` is statically known to have type `u8` is rejected immediately at definition time, and `DependentHead<T, value>` never waives concrete type validation at instantiation.
   - Inside an unknown dependent domain, only operations backed by existing descriptor evidence are allowed—no unverified call or arithmetic capability is granted.

#### Expressions Permitted Inside Deferred Index Positions

Deferred index positions support structured compile-time expressions whenever their operands have definition-side domain evidence:

| Expression Form | Example | Definition-Side Checking | Call-Site Execution & Boundaries |
|---|---|---|---|
| Unary & binary ops | `Indexed<not flag>`, `Indexed<flag and true>`, `IntIndexed<n + 1>` | Checks operand domains and operator evidence | Evaluates concrete index; boolean short-circuiting skips unselected producer branch; fixed-width machine integers still require range evidence (never bypassed by `defer`) |
| Conditional (`if`) | `Indexed<if flag { false } else { true }>`, `Identity<if flag { bool } else { u8 }>` | Checks condition domain and **both** branches (type errors in unselected branch are still caught) | Evaluates condition and executes **only** the selected branch (unselected producer never runs) |
| Scoped blocks (`do { ... }`) | `Indexed<do { var selected = flag; selected = not selected; selected }>` | Standard scope, mutability, and shadowing checks (`let` reassignment or assigning integer to `bool` is rejected) | Evaluates block to final index; local bindings may also forward pending `Type` and dependent values (`do { let U = T; let item = value; DependentHead<U, item> }`), preserving pending status across nested applications |
| Loops (`while` / `break` / `continue`) | `IntIndexed<do { var k = 0; while k < n { k = k + 1; }; k }>` | Checks loop condition and body under available domain evidence (zero iterations cannot hide body type errors) | Executes iterations under the compile-time execution budget; does not imply arbitrary iteration protocols or dynamic calls are all connected |
| Pattern matching (`match`) | `Indexed<flag match { true => false, false => true }>`, `Indexed<choice match { .none => false, .some(v) => not v }>` | Checks patterns, binding domains, branch types, and exhaustiveness—`defer` never waives any of these | Selects and evaluates the matching branch according to the concrete value |

~~~flurry
enum MaybeBool {
    none,
    some(bool),
}

comptime fn keep_computed_index(
    flag: bool,
    choice: MaybeBool,
    cb1: defer fn(Indexed<if flag { false } else { true }>) -> Indexed<not flag>,
    cb2: defer fn(
        Indexed<choice match {
            .none => false,
            .some(v) => not v,
        }>
    ) -> bool,
) -> bool {
    true
}

-- Rejected at definition time: assigning an integer to a `bool` local inside
-- a deferred index block fails even if `bad_index_block` is never called.
-- comptime fn bad_index_block(flag: bool, cb: defer fn(Indexed<do {
--     var selected = flag;
--     selected = 1;
--     selected
-- }>) -> bool) -> bool { true }
~~~

#### Fixed Value Prefix + `Type` Variadics, Nominal Types, and Computed Tuple Packs in Deferred Signatures

1. **Fixed value prefix with `Type` variadic**: Heads combining a fixed value prefix with a `meta.List<Type>` tail reuse the same input plan inside deferred signatures—supporting `Pack<flag, T>`, `Pack<flag, ...types>`, and `Pack<.Es = types, flag>`.
2. **Nominal types and typealiases**: Deferred signatures apply uniformly to `struct`, `enum`, `newtype`, and `typealias` applications such as `defer fn(Holder<T>) -> Holder<T>`. At the call site, the concrete `Holder` instance is formed and its trait constraints are checked; `typealias` follows standard alias rules, and neither nominal identity nor `newtype` abstraction boundaries are erased.
3. **Computed tuple unpacking into fixed-parameter heads**: A fixed-parameter head in a deferred signature may unpack a computed tuple, such as `Pair<...packet(T)>` where `packet` returns `Tuple<Type, Type>`:
   - Definition checking uses the already-formed tuple return domain to verify field arity and each slot's domain without guessing the concrete `Type` values inside the pack.
   - Non-tuple producers, too many or too few fields, and statically known wrong field domains are rejected at definition time.
   - At the call site, the producer executes, its contract failures propagate normally, and the resulting tuple completes the type application.
   - **Empty tuple pack vs. void `()`**: An empty tuple pack contributes zero positional arguments, yet its producer **must still execute**, and any failure in it precedes subsequent default evaluation. An empty tuple pack can be obtained with `comptime fn empty(...items: Args) -> Args where Args { items }`—a `void` function returning `()` is **not** a substitute for an empty tuple pack.

~~~flurry
pure comptime fn FixedPair<A, B> -> Type { A }
pure comptime fn DefaultPair<.A: Type = bool, .B: Type = u8> -> Type { A }

comptime fn pair_packet(T: Type) -> Tuple<Type, Type> { (T, bool) }
comptime fn empty(...items: Args) -> Args where Args { items }
comptime fn do_nothing() {}

-- Valid: `pair_packet(T)` has statically known return domain `Tuple<Type, Type>`,
-- matching `FixedPair<A, B>`'s two `Type` slots.
comptime fn accept_computed_pair(
    T: Type,
    cb: defer fn(FixedPair<...pair_packet(T)>) -> FixedPair<...pair_packet(T)>,
) -> bool {
    true
}

-- Valid: `empty()` returns an empty tuple pack, executing before `.A` and `.B` defaults.
comptime fn accept_empty_pack(
    cb: defer fn(DefaultPair<...empty()>) -> bool,
) -> bool {
    true
}

-- Rejected at definition time: `do_nothing()` returns void `()`, NOT an empty tuple pack.
-- comptime fn bad_void_pack(
--     cb: defer fn(DefaultPair<...do_nothing()>) -> bool,
-- ) -> bool { true }

-- Rejected at definition time: `DependentHead<bool, byte_val>` visibly mismatches
-- `value: bool` against `byte_val: u8` without waiting for a call site.
-- comptime fn bad_dependent_head(
--     byte_val: u8,
--     cb: defer fn(DependentHead<bool, byte_val>) -> bool,
-- ) -> bool { true }
~~~

| Deferred Normal-Form Feature | Definition-Side Verification | Call-Site Verification |
|---|---|---|
| All-`Type` head (`Pair<T, .U = T>`) | Slot names, arity, `Type` domains | Evaluates omitted dependent defaults (`U`, `V`) |
| `Type` variadic (`Pack<T, ...types(T)>`) | Prefix/tail boundary, list domain, producer stage | Executes `types(T)`, checks contract failures |
| Dependent value domain (`DependentHead<T, value>`) | Substitutes known `Type`, preserves descriptor for pending `T` | Substitutes concrete `T`, enforces domain & integer ranges |
| Index `if` / `match` / `while` / `do` block | Checks **all** branches, loop body, mutability, exhaustiveness | Executes selected path under comptime budget |
| Computed tuple unpack (`FixedPair<...packet(T)>`) | Checks tuple arity and each slot's domain | Executes producer (incl. empty pack) before defaults |

---

### Trait Bound Shorthand

~~~flurry
fn duplicate(value: T) -> Tuple<T, T>
where T :- Copy
{
    (value, value)
}

test {
    let (first, second) = duplicate(8u32);
    println("{} {}", first, second);
}
~~~

The `T :- Copy` clause provides the static evidence needed to deliver `value` twice in `(value, value)`. Removing that bound makes the definition ill-typed: Flurry never grants unconditional duplication of an arbitrary move-by-default (`Once`) type `T`.

A single `:-` clause can assert multiple positive trait requirements using `+` (while negative requirements remain in `requires` clauses):

~~~flurry
trait Readable {
    fn read(*self) -> u32;
}

trait Tagged {
    fn tag(*self) -> u32;
}

fn describe(value: *T)
where T :- Readable + Tagged
{
    println("{} {}", value.tag(), value.read());
}
~~~

`T :- Readable + Tagged` desugars to declaring `T: Type` together with `requires T :- Readable + Tagged`. It obtains compile-time evidence for both traits without adding any extra runtime parameters; selecting the concrete trait implementations follows Flurry's normal trait-resolution rules.

A complete program supplying both implementations for a concrete `struct`:

~~~flurry
struct Reading {
    value: u32,
}

impl Readable for Reading {
    fn read(*self) -> u32 {
        self.value.*
    }
}

impl Tagged for Reading {
    fn tag(*self) -> u32 {
        1
    }
}

test {
    let reading = Reading { value: 7 };
    describe(reading.ref);
}
~~~

Output: `1 7`. `describe`'s definition relies strictly on the two declared trait interfaces, while the call site supplies the implementation evidence for `T = Reading`.

---

### Bare Parameters in Memory Effects

~~~flurry
predicate modify(target) -> MemoryEffect {
    read<target> and write<target>
}
~~~

Because `modify` explicitly returns `MemoryEffect`, the bare parameter `target` is shorthand for `quote target: lift Any`. The explicit form below defines the exact same predicate:

~~~flurry
predicate modify(quote target: lift Any) -> MemoryEffect {
    read<target> and write<target>
}
~~~

This declaration constructs a **memory-access specification** over the quoted symbol `target`. It neither executes any memory read or write when the predicate is defined nor requires the `comptime` keyword.

---

### Quote Bindings Describing Access Locations

~~~flurry
predicate copy_region(source, target) -> MemoryEffect {
    read<source> and write<target>
}

fn copy_value(source: *u32, target: *u32)
where outcomes copy_region(source, target)
{
    let value = source.*;
    target.* = value;
}

test {
    var source: u32 = 7;
    var target: u32 = 0;
    copy_value(source.ref, target.ref);
    println("{}", target);
}
~~~

Output: `7`.

Observe the clean separation of stages between the contract and the function body:

- In `predicate copy_region(source, target) -> MemoryEffect`, `source` and `target` are **quoted symbol bindings** used to construct a static specification of which memory locations may be accessed.
- In `fn copy_value(source: *u32, target: *u32)`, the identically named parameters are **ordinary runtime pointers**; the actual dereference reads and writes occur only when `copy_value` executes at runtime.
- `outcomes copy_region(source, target)` specifies an **upper bound** on permitted memory effects: it restricts what `copy_value` may touch, but it does **not** by itself prove that `target` is writable, nor does it assert that `source` and `target` are non-aliasing.

---

## Key Differences from Rust, Zig, C, and C++

Different systems languages draw the boundary between compile-time computation, generic instantiation, and type-level programming in different places. The distinctions below highlight how Flurry's staged model compares so that readers coming from those languages do not transfer incompatible assumptions:

- **Rust (`const fn`)**: Rust's `const fn` allows a single function definition to be invoked either at runtime or within a restricted compile-time constant-evaluation environment ([Rust const evaluation](https://doc.rust-lang.org/reference/const_eval.html)). Flurry instead separates `comptime fn` execution from runtime function instances explicitly: a `comptime fn` runs at compile time, while a parameterized runtime `fn` produces a specialized runtime instance whose body does not automatically evaluate at compile time.
- **Zig (`comptime`)**: Zig permits interpreting ordinary functions inside a `comptime` context when called with compile-time-known inputs ([Zig comptime](https://ziglang.org/documentation/master/#comptime)). In Flurry, ordinary runtime functions cannot be arbitrarily executed early merely because their call-site arguments happen to be constants; compile-time execution requires an explicit `comptime fn` declaration, and compile-time specialization of a runtime function requires explicit `where` clauses or `comptime` parameters.
- **C (`typedef` and macros)**: C does not provide functions that return `Type` values; type abstraction and code generation are organized through `typedef` declarations, preprocessor macros, or external code generators ([C11 §6.7.8](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)). Flurry treats `Type` as a first-class compile-time value computed by typed `comptime fn`s and preserved symbolically by normal-form heads.
- **C++ (templates and alias templates)**: C++ expresses analogous type-level computations using class/function templates, specialization, and alias templates ([C++ alias templates](https://eel.is/c++draft/temp.alias)). Flurry unifies parameter lists and clauses over the same expression syntax while explicitly separating reducing `comptime fn` calls (`F(T)`) from non-unfolding normal-form heads (`F<T>`) and checking generic definitions up front against declared interface contracts rather than waiting for post-substitution checking.

| Language | Primary Compile-Time / Type Mechanism | Ordinary Function Callable at Compile Time? | Normal-Form Head vs. Reducing Type Computation |
|---|---|---|---|
| **Flurry** | Explicit `comptime fn`, `where` clauses, `comptime` / `quote` params, `pure comptime fn F<...>` | No — requires `comptime fn` | Syntactically and semantically distinct (`F<T>` preserves head; `F(T)` reduces) |
| **Rust** | `const fn`, generics, `const` generics | Only when marked `const fn` (restricted subset) | Type aliases expand transparently; structs/enums are nominal |
| **Zig** | `comptime` parameters and `comptime` evaluation contexts | Yes — ordinary functions may be interpreted at `comptime` | Type-returning functions execute to produce nominal structs/types |
| **C** | `typedef`, preprocessor macros, external generators | No | No type-returning functions |
| **C++** | Templates, `constexpr` / `consteval`, alias templates | Only `constexpr` / `consteval` | Class templates are nominal; alias templates transparently substitute |

---

## Runtime Implementation Design Guide

When lowering a specialized runtime function instance into IIR and machine code, the runtime representation follows a strict **stage-erasure without semantic-erasure** principle:

1. **Retain only runtime-delivered inputs and operations**:
   - Every clause parameter (`where T`, `where n: usize`) and every `comptime` parameter slot on an ordinary runtime function is erased from the runtime calling convention and parameter ABI.
   - Erasing a `comptime` parameter slot does **not** erase the code paths, constant values, types, trait dictionaries, or dependencies selected by that parameter's value. Those selections have already shaped the specialized instance body before lowering.
2. **Materialize expanded `quote` operations**:
   - Any runtime operations produced by expanding or splicing `quote` inputs (including contextual bindings resolved via `implicit quote`) become ordinary runtime operations inside the lowered instance and follow normal resource, effect, and ABI rules.
3. **Deliver runtime representations honestly**:
   - Whenever a return value, closure environment, runtime-dependent handle (such as a custom allocator pointer passed via `quote`), or dynamic trait interface genuinely requires runtime storage, it is lowered using its real, statically typed runtime representation.
   - Compile-time `Type` values, unexpanded normal-form descriptors, and quoted code descriptions can **never** leak into runtime as untyped or ill-defined universal containers.

| Source Construct | Present in Runtime Parameter ABI? | Runtime Artifact Produced |
|---|---|---|
| Clause `Type` parameter (`where T`) | No | Specialized layout, monomorphized operations, and resolved trait methods |
| Clause value parameter (`where tag: T`) | No | Reconstructed constant embedded in lowered instance (including inside closures) |
| Ordinary `comptime` parameter | No | Selected `inline if` branches, materialized runtime fields (if mixed aggregate), constants |
| `quote` / `implicit quote` parameter | Only if expanded code references runtime bindings | Spliced runtime expressions/statements and any live runtime environment bindings they require |
| Ordinary runtime parameter | Yes | Standard ABI parameter slot with declared layout, move/copy semantics, and drop obligations |

---

## Compiler Implementation Guide

This section documents the core architectural invariants, data representations, checking pipelines, and current implementation boundaries of the Flurry compiler (`luna`) for staged parameters, clauses, deferred signatures, nominal comptime values, and higher-order comptime callbacks.

### Input Registration, Normalization, Instantiation, Dependency Graph, and Cache Keys

#### Per-Input Metadata and Normalization vs. Instantiation

For every parameter and clause entry of a declaration, the compiler records four orthogonal pieces of metadata:

1. **Binding identity**: The unique declaration-scoped binding ID (never re-resolved by raw textual name after elaboration).
2. **Supply mode**: Positional, named optional (with default expression), implicit, or variadic collection.
3. **Stage**: Compile-time (`comptime` / clause), quoted (`quote` / `implicit quote`), or runtime.
4. **Required interface**: Expected domain (`Type`, concrete or dependent value type, code kind and context, trait bounds).

Checking splits cleanly across two cooperating phases:

- **Normalization (definition-side checking)** validates that every operation in the signature and body is justified by the declared interface and produces normalized IR with resolved binding identities.
- **Instantiation (call-site specialization)** substitutes concrete arguments along those preserved binding identities rather than re-parsing or textually re-resolving names.

#### Preserving Normal Forms in Normalized IR

Normalized IR preserves every normal-form head together with its argument list verbatim. Even when a normal-form head's body trivially returns one of its parameters (such as `pure comptime fn Identity<T> -> Type { T }`), the compiler **must never**:

- replace `Identity<T>` with `T` during normalization; or
- assert the equality `Identity<T> == T` to the type solver.

#### Responsibility Boundary Between Type Checking and Program Verification

The compiler keeps type-level obligations and program-verification obligations strictly separated:

| Obligation Category | Handled By | Examples |
|---|---|---|
| Type parameters, normal-form identity, trait bounds (`T :- Copy`) | Type checker / PTC (Proposition Type Checker) | `Identity<u32> != u32`, `T :- Readable + Tagged`, domain compatibility |
| Memory-effect predicates, runtime reachability, default-computation termination/P3, preconditions | Program verification layer | `outcomes copy_region(source, target)`, `requires n > 0usize`, runtime P3 default checks |

PTC handles **only** type propositions; it never attempts to solve runtime memory-effect specifications or aliasing obligations.

#### `quote` Input Identity and `Any` Recovery

A `quote` input registers both the **exact referenced symbol identity** and its **contextual environment identity**—storing only a bare identifier string is forbidden because it breaks hygiene and shadowing. When quoted code is recovered from an erased `Any`/`any` container, the checker verifies both the actual code kind (expression, statement, symbol, etc.) and the required contextual environment; an unknown query result never opens arbitrary splicing.

#### Declaration-Order Dependency Graph

The compiler constructs the signature dependency graph strictly in declaration order:

1. Register clause bindings (`where ...`) left to right.
2. Register ordinary parameter types and their supply/default expressions left to right.
3. Register the return type and result-side contracts (`ensures`, `outcomes`).

Every edge in this dependency graph is tagged with one of three exact dependency kinds:

| Edge Kind | What Downstream Needs | Requires Immediate Evaluation? | Diagnostic When Unsatisfied |
|---|---|---|---|
| **Concrete value** | The actual evaluated compile-time value (e.g., `Selected(flag)`, array length, `inline if` condition) | **Yes** — must complete before dependent step proceeds | Missing `comptime` value / stage mismatch |
| **Type fact** | The binding's type or trait evidence (e.g., `value: T`, `T :- Copy`) | **No** — satisfied by declaration-side interface | Missing operation evidence / unsatisfied trait bound |
| **Runtime symbol** | A quoted symbol and its binding context (e.g., `read<source>`, `quote` param) | **No** — satisfied by symbol/context binding without reading runtime value | Missing code context / invalid symbol binding |

Tagging each edge precisely allows the compiler to distinguish three fundamentally different errors cleanly: a missing compile-time value, missing trait/operation evidence, and missing quoted code context.

#### Instance Cache Keys and Failure Hygiene

Every entry in the specialization/instance cache is keyed by the full semantic tuple:

- The target declaration identity;
- All semantic compile-time arguments (types, values, specialized callback identities, and formed deferred signatures);
- Relevant environment dependencies; and
- The implementation origin (e.g., inherent `impl` vs. trait `impl` vs. trait default body).

Two hard hygiene invariants govern the cache:

1. **No poisoned cache entries**: Stage failures, compile-time diagnostics, contract violations, and execution budget exhaustion **never** produce a valid cached instance.
2. **No runtime fallback**: If a required compile-time evaluation fails, compilation rejects the program; the runtime never retains a fallback stub that attempts to finish failed compile-time work at runtime.

---

### Closed Nominal (`struct` and `enum`) Values as `comptime` and Normal-Form Inputs

The compiler supports passing **closed nominal `struct` and `enum` values**—including nested payloads, generic nominal instantiations, and default-parameter forwarding—into `comptime` parameters of ordinary runtime functions:

~~~flurry
struct Settings { enabled: bool }
enum Mode where T { disabled, configured(T), }

fn enabled(comptime mode: Mode<Settings>) -> bool {
    mode match {
        .disabled => false,
        .configured(settings) => settings.enabled,
    }
}

fn example() -> bool {
    enabled(Mode<Settings>.configured(Settings { enabled: true }))
        and not enabled(Mode<Settings>.disabled)
}
~~~

#### Frozen Nominal Representation Invariants

When freezing a nominal `struct` or `enum` value as a compile-time specialization input:

1. **Full nominal identity preserved**: The frozen representation stores the complete nominal type declaration (including generic arguments), the distinction between `struct` and `enum`, the active variant index (for `enum`), and every field value.
2. **No structural conflation**: Two values with different nominal types, different variants, or different payloads never share an instance identity even if their shapes look identical (e.g., `struct A { x: bool }` vs. `struct B { x: bool }`).
3. **Checked reconstruction**: When reconstructing the value for a specialized body, the compiler instantiates the declared field types from the nominal declaration and rejects any invalid variant index, wrong field count, or mismatched field type.
4. **Closed-value boundary**: Every field must itself inhabit a supported closed value representation. Pointers, live runtime handles, and active mutable environments **cannot** smuggle across the stage boundary by being wrapped inside a `struct` or `enum`.

#### Field Defaults, Chained Projections, Destructuring Forwarding, and Invalidation

An already-obtained `comptime` `struct` parameter can feed dependent defaults, chained field projections, local bindings, and record-pattern destructuring:

~~~flurry
fn choose(comptime flag: bool) -> bool { flag }

fn configured(
    comptime settings: Settings,
    comptime .flag: bool = settings.enabled,
) -> bool {
    flag
}

fn forward(comptime settings: Settings) -> bool {
    let { enabled } = settings;
    choose(enabled)
}
~~~

Strict rules preserve soundness across projections and local bindings:

- **Full nominal identity through chained projections**: Multi-level field projections (e.g., `outer.inner.enabled`) retain full nominal type identity at every step.
- **No producer re-execution**: Binding a local alias (`let { enabled } = settings;`) reuses the already-obtained compile-time input and never re-calls the expression that produced `settings`.
- **Invalidation on runtime mutation or address escape**: Once a field is written at runtime (`settings.enabled = false;`) or the root object's address escapes (`let p = settings.ref;`), the compiler immediately invalidates prior completed-value evidence for that storage; subsequent reads cannot continue treating the stale field value as a compile-time input.
- **No structural promotion of runtime locals**: An ordinary runtime local variable with type `Settings` never becomes a valid `comptime` argument merely because it has the same struct shape.

~~~flurry
-- Rejected: mutating `settings.enabled` invalidates the comptime value evidence.
fn invalid_after_write(comptime settings: Settings) -> bool {
    var copy = settings;
    copy.enabled = false;
    choose(copy.enabled)
}
~~~

#### Staged `match` Folding on Determined `enum` Configurations

A determined `comptime` `enum` parameter may also drive `match` expressions in subsequent staged defaults or local bindings:

~~~flurry
fn configured_mode(
    comptime mode: Mode<Settings>,
    comptime .flag: bool = mode match {
        .configured({ enabled }) if enabled => true,
        _ => false,
    },
) -> bool {
    flag
}
~~~

Properties of staged pattern matching:

| Feature | Staged Matching Behavior |
|---|---|
| Supported container patterns | Tuples, nominal `struct`s, nominal `enum`s, and structural records |
| Candidate order & short-circuiting | Candidates tested strictly top to bottom; once a branch matches, later candidates and other bodies are never evaluated |
| Guards (`if cond`) | Evaluated **only** after the candidate pattern succeeds; failed candidate bindings never leak to subsequent candidates |
| Disjunction (`or`) & sequential (`and ... is ...`) | Preserves disjunction binding renaming and left-to-right `and ... is ...` evaluation order |
| Forwarding result | A closed value produced by staged `match` may be bound to a local and passed to another `comptime` parameter |
| Folding scope boundary | Relies on supported immutable expression folding; arbitrary function calls, side effects, and unsupported advanced patterns do **not** automatically gain staged folding |

#### Closed Nominal Values as Normal-Form Head Arguments

Closed nominal values may also serve as value arguments to normal-form heads, including cases where the value parameter's domain depends on an earlier `Type` parameter of the head:

~~~flurry
pure comptime fn Configured<T, mode: Mode<T>> -> Type { bool }

typealias Enabled = Configured<
    Settings,
    Mode<Settings>.configured(Settings { enabled: true }),
>;

comptime fn is_enabled(ty: Type) -> bool {
    ty match {
        Configured<'Settings, .configured({ enabled: true })> => true,
        _ => false,
    }
}
~~~

Step-by-step semantics of checking and matching `Configured`:

1. **Dependent substitution at application**: When checking `Configured<Settings, ...>`, the compiler substitutes `T = Settings` into `mode: Mode<T>`, obtaining `Mode<Settings>`, and validates the variant and fields against `Mode`'s actual declaration.
2. **Constant pattern grounding (`'Settings`)**: Inside `is_enabled`, `'Settings` is a constant pattern matching the exact type `Settings`. Only after `'Settings` succeeds does the pattern checker know the concrete type `Mode<Settings>` needed to type-check the nested `.configured({ enabled: true })` payload pattern.
3. **Normal-form preservation**: Matching `Configured<...>` recovers the **saved arguments** of the normal-form head; `Configured`'s body is **not** executed, and `Enabled` does **not** become `bool` even though `Configured`'s body returns `bool`.
4. **Metadata & error rejection**: Nominal values are rejected whenever declaration metadata is missing, or when the type, variant, field count, or field type fails validation. A general value pattern depending on a still-undetermined earlier type binding remains subject to current contextual pattern-elaboration limits.

#### Shared Checking Budget and Lazy Enum Variant Instantiation

To prevent pathological compile-time blowup while maintaining complete soundness, checking a group of normal-form inputs shares a single **checking budget** that accounts for both type substitution and nominal layout expansion:

- **Lazy variant checking**: When checking an `enum` value, the compiler instantiates **only the selected variant's payload**, never expanding unrelated variants. Payloadless variants (such as `.disabled`) still verify their complete type arguments (e.g., `Settings` in `Mode<Settings>.disabled`).
- **Atomic failure on budget exhaustion**: Running out of budget **never** publishes a partially checked normal form or half-reconstructed value. If a subsequent check provides sufficient budget, the normal form can be re-checked cleanly from scratch.

---

### Higher-Order `comptime` Functions, Specialized Instances, and Live Capturing Closures

#### Higher-Order `comptime` Callbacks in Deferred Signatures

A `comptime fn` can accept another `comptime fn` as a higher-order input and invoke it inside `defer` parameter and return domains:

~~~flurry
comptime fn Select(T: Type) -> Type { T }

comptime fn keep(
    select: comptime fn(Type) -> Type,
    T: Type,
    value: defer select(T),
) -> defer select(T) {
    value
}

const answer = keep(Select, bool, true);
~~~

Call-site resolution and safety guarantees:

1. **Order of formation**: At `keep(Select, bool, true)`, the call site first obtains `select = Select` and `T = bool`, invokes `Select(bool) -> bool` to form `value`'s expected type and the return type, and then checks `true` against `bool`.
2. **Identity over signature**: Two distinct callbacks with identical function type `comptime fn(Type) -> Type` that return different `Type`s are never conflated.
3. **Transitive dependencies & contract failure**: Any named function dependencies required by the callback are pulled into the checked evaluation environment automatically. A contract failure inside the callback aborts type formation cleanly.
4. **Stage enforcement**: An ordinary runtime function cannot impersonate a `comptime fn` callback.

#### Input Freezing for Capture-Free Named Instances vs. Specialized Generics

The input-freezing path supports capture-free named `comptime` functions, their specialized generic instances, and any such functions returned by compile-time producers:

- Freezing records the **declaration identity plus complete specialization arguments**—never a live interpreter environment.
- Specialized generic instances with identical runtime/call signatures remain strictly distinguished by their specialization arguments:

~~~flurry
comptime fn SelectFixed(ignored: Type) -> Type where T { T }

const first = keep(SelectFixed<bool>, bool, true);
const second = keep(SelectFixed<u8>, bool, 7);
~~~

Both `SelectFixed<bool>` and `SelectFixed<u8>` have call signature `comptime fn(Type) -> Type`, yet `first` resolves `value: bool` and `second` resolves `value: u8`. When restoring a frozen callback input, the compiler runs the full function-instantiation and constraint-checking pipeline: storing a declaration ID can **never** bypass `requires` clauses or discard specialization arguments to call an unspecialized body.

Implementation boundaries for frozen higher-order inputs:
- Capturing closures must be distinguished between reconstructible read-only snapshots and shared mutable capture environments (detailed in later subsections).
- Aggregates containing executable members still require ongoing refinement in frozen input representation.
- These are current compiler implementation boundaries, not language-level restrictions on closure expressiveness, and normal-form head identity rules remain untouched.

#### Capturing Closures as Live Values in Deferred Signatures

A `comptime` closure that captures completed `Type` values or built-in scalars can also compute subsequent parameter and return domains inside a `comptime fn` call:

~~~flurry
typealias Selector = %{selected: Type} comptime fn() -> Type;

comptime fn make_selector(selected: Type) -> Selector {
    || selected
}

comptime fn keep_selected(
    select: Selector,
    value: defer select(),
) -> defer select() {
    value
}

const selected = keep_selected(make_selector(bool), true);
~~~

At an ordinary call site of a `comptime fn`, the compiler passes the completed capturing closure as a **live value** into the deferred type annotations:

- **Shared capture graph in declaration order**: All parameter domains and the return domain within a single call share the exact same live capture graph, evaluated in declaration order. Any mutation to captured state performed while computing a parameter or return annotation persists into the final execution of the function body.
- **Preserved static context**: Dependent declarations, enclosing generic `Type` bindings, and type premises already established at the caller remain intact throughout annotation evaluation.
- **No persistence leak**: Live closure values are **never** written into normal-form type identities or persistent module-level type descriptors.

| Callback Kind | Allowed in `comptime fn` Live Call Annotations? | Allowed in Frozen Evidence / Normal-Form Inputs? |
|---|---|---|
| Capture-free named `comptime fn` (incl. specialized `F<T>`) | Yes | Yes (declaration ID + specialization args) |
| Read-only capturing `comptime` closure (over `Type`, lists, scalars, etc.) | Yes (live graph) | Yes (via checked read-only snapshot factory) |
| Mutating / shared-state capturing `comptime` closure | Yes (live graph, single-call state preserved) | **No** — cannot simulate shared mutable state via snapshot |
| Runtime `fn` or runtime closure | **No** — stage mismatch | **No** — stage mismatch |

---

### Explicit `comptime` Callbacks in Runtime Functions, Body Forwarding, Aliasing, and Mixed Destructuring

#### Passing Named `comptime` Callbacks to Runtime Functions

An ordinary runtime function can declare an explicit `comptime` parameter that accepts a named `comptime fn` (or a specialized generic instance of one) and invokes it inside `defer` parameter and return domains:

~~~flurry
comptime fn Selected() -> Type where T { T }

fn keep(
    comptime select: comptime fn() -> Type,
    value: defer select(),
) -> defer select() {
    value
}

fn boolean() -> bool { keep(Selected<bool>, true) }
fn byte() -> u8 { keep(Selected<u8>, 9) }
~~~

How this pipeline executes across elaboration and instantiation:

1. **Call-site dependency injection**: Because the definition-stage evaluation environment of `keep` cannot predict which callback a future caller will supply, the call site injects the chosen callback's declaration dependencies when instantiating `keep`.
2. **Instance identity and ABI erasure**: The specialized instance identity records both the callback's declaration and its generic arguments (`Selected<bool>` vs. `Selected<u8>`). Once specialized, the final runtime signature eliminates the `select` parameter slot entirely (`fn(bool) -> bool` and `fn(u8) -> u8`).
3. **Uniform coverage**: Optional callback defaults, explicit overrides, forwarding between functions with deferred signatures, and computed named callbacks returned by `comptime` producers all travel along this same path.
4. **Strict stage & domain checking**: An ordinary runtime function cannot masquerade as a `comptime` callback, and `value` is checked strictly against the concrete type returned by `select()`.
5. **Implementation boundaries**: This path does **not** imply that an arbitrary fixed-signature function body can defer all call-site type computations, nor that closures capturing mutable environments are already wired for runtime instantiation.

#### Fixed-Signature Body Forwarding Across Call Layers

An outer runtime function may have a completely fixed (non-deferred) signature while its body forwards an explicit `comptime` callback into an inner function with a deferred signature:

~~~flurry
fn forward_boolean(
    comptime select: comptime fn() -> Type,
    value: bool,
) -> bool {
    keep(select, value)
}

fn selected_boolean() -> bool {
    forward_boolean(Selected<bool>, true)
}
~~~

Even though `forward_boolean`'s own parameter (`bool`) and return (`bool`) domains are fixed, `keep(select, value)` inside its body depends on the concrete `select` supplied by the caller:

- The compiler records this **body-level staged dependency** without prematurely demanding a concrete value for `select` at `forward_boolean`'s definition site.
- The dependency propagates across arbitrary layers of direct forwarding, independent of source declaration order.
- Calling `forward_boolean(Selected<u8>, true)` is rejected once `select` arrives because the fixed `bool` argument cannot satisfy `keep(Selected<u8>, ...)`'s `u8` parameter domain.
- **No error hiding**: Known type errors elsewhere inside an uncalled function body are still diagnosed immediately and cannot hide behind body-level deferred checking.

#### Immutable Local Aliasing and Field Projection

Merely passing a `comptime` value as an ordinary runtime argument does not by itself trigger deferred body checking. Within a function body, however, immutable local bindings (`let`) and field projections preserve the identity of an already-obtained explicit `comptime` input without re-executing its producer:

~~~flurry
fn forward_alias(
    comptime select: comptime fn() -> Type,
    value: bool,
) -> bool {
    let chosen = select;
    let again = chosen;
    keep(again, value)
}
~~~

Rules governing local aliases and projections of `comptime` inputs:

1. **Zero producer re-execution**: `let chosen = select; let again = chosen;` copies only the already-obtained compile-time identity; if `select` came from a producer call at the call site, that producer is never re-invoked.
2. **Storage elimination for stage-exclusive values**: When a callback (or a comptime-only configuration struct/tuple) has all of its uses completely consumed by staged compile-time computations, those aliases occupy **zero runtime storage**.
3. **No promotion of runtime locals**: Binding an ordinary runtime variable with `let` never turns it into a `comptime` input.
4. **Field projections and chained aliases**: Reading a field from a completed configuration (`let chosen = config.select;` or `let alias = config; let chosen = alias.select;`) or extracting a boolean from a nested configuration for type selection preserves full nominal type identity and generic arguments (and checks field labels on structural records) without re-running the configuration producer.
5. **Runtime representation retention**: If a configuration type has a normal runtime representation (not stage-exclusive) and remains live at runtime, aliasing does **not** omit its runtime binding or its `Drop` cleanup obligations. Nor does aliasing ever erase the actual type returned by the chosen callback.
6. **Invalidation by mutation or address escape**: Writing to a field or taking the address of the storage immediately invalidates prior completed-value evidence for that storage; subsequent reads cannot reuse stale comptime identity.
7. **Current boundary**: General dependency recovery across higher-order function values, methods, and arbitrary local computations still has unwired cases.

#### Tuple and Record Destructuring with Mixed `comptime`/Runtime Materialization

Staged identity is equally preserved across immutable tuple and record destructuring—such as `let (chosen, unused) = config;` or `let { select } = config;`—including nested tuples. When a single `comptime` aggregate carries **both** a stage-exclusive `comptime` callback and ordinary runtime data, the compiler executes a unified **alias-elimination and mixed-materialization plan**:

~~~flurry
fn from_config(comptime config: Tuple<comptime fn() -> Type, bool>) -> bool {
    let (chosen, value) = config;
    keep(chosen, value)
}
~~~

Step-by-step lowering of `from_config`:

1. At the call site, `config` is obtained at compile time; `chosen` resolves `keep`'s deferred signature and checks `value`'s type against it.
2. Because `chosen` is consumed strictly at compile time, it generates **no runtime storage**.
3. Because `value: bool` is used as runtime data, the compiler materializes `value` as an ordinary runtime binding initialized directly from the completed field snapshot—without re-executing whatever producer created `config`.
4. **Chained aliases cooperate**: Giving `chosen` further immutable aliases after destructuring shares the same elimination plan; consumed intermediate aliases never block ordinary fields from materializing into runtime bindings.
5. **Snapshot vs. mutable runtime storage**: Once `value` is materialized as a runtime binding, its initial compile-time snapshot is strictly separated from its subsequent runtime storage state. Taking its address, mutating it (if bound with `var`), or capturing it in a runtime closure operates on the **runtime binding**—the compiler never rewrites those accesses back into reads of the initial constant.
6. **Safety fallback**: If unconsumed references to a comptime-only field or unsupported in-pattern computations remain, the structural transformation declines to eliminate the stage-exclusive storage and reports the stage violation instead of silently dropping data.

#### Multi-Step Pure-`comptime` Sub-Pack Destructuring and Runtime Guards

A pure-`comptime` sub-pack nested inside a mixed aggregate does not need to be unpacked in a single giant pattern; it may be destructured across multiple sequential `let` statements:

~~~flurry
fn nested_config(comptime config: Tuple<Tuple<comptime fn() -> Type>, bool>) -> bool {
    let (callbacks, value) = config;
    let (chosen,) = callbacks;
    keep(chosen, value)
}
~~~

Here `callbacks` participates in the exact same alias-elimination plan: its intermediate pure-stage destructuring never blocks `config`'s outer `value` field from materializing cleanly. Multiple callbacks across nested sub-packs preserve each callback's individual identity, and selecting a callback that returns the wrong type fails normal call-domain checking. Any ordinary resource fields in the outer configuration retain full cleanup obligations on both normal returns and early exits.

Pure-`comptime` sub-pack destructuring may also carry a **runtime guard** and `else` exit branch:

~~~flurry
fn checked_nested_config(
    comptime config: Tuple<Tuple<comptime fn() -> Type>, bool>,
    ready: bool,
) -> bool {
    let (callbacks, value) = config;
    let (chosen,) if accept(ready) = callbacks else { return fallback(); };
    keep(chosen, value)
}
~~~

Exact guard-preservation rules:
- The transformation eliminates **only** the read of the completed pure-`comptime` subject (`callbacks`); the runtime guard `accept(ready)` and the failure exit branch `{ return fallback(); }` are **always preserved**.
- Multi-layer guards evaluate strictly once each in source order; if an earlier layer fails, later guards do not run.
- Any outer runtime resources already acquired (such as `value` if it owns a resource) are cleaned up properly on early exit.
- Any other surviving runtime references remain intact, and stage-exclusive values remain barred from runtime storage.

#### Resource Cleanup for Unused Bindings and Ignored (`_`) Fields

Eliminating compile-time callback fields must **never** accidentally drop cleanup responsibilities for ordinary runtime fields:

1. **Unused named bindings**: Even if an ordinary field is bound (`let (chosen, guard_token) = config;`) and never subsequently read, it keeps its runtime storage and `Drop` cleanup in the exact standard reverse-declaration order on both normal scope exit and early `return`.
2. **Wildcard (`_`) ignored fields**: Ignoring an ordinary field with `_` does **not** waive its resource responsibility. The transformation preserves the complete runtime-layout sub-pattern and residual subject so standard pattern-cleanup logic handles undelivered fields and the parent object:
   - Ignored residual resources are dropped at the **end of the pattern statement**;
   - Named runtime bindings remain live until the **end of their enclosing scope**.
3. **Diagnostic fidelity**: Every generated materialization node maintains its own independent cleanup boundary and retains original source spans for accurate diagnostics.

| Pattern Shape on Mixed `Tuple<comptime fn() -> Type, Resource>` | Callback Storage | `Resource` Storage & Drop Point |
|---|---|---|
| `let (chosen, res) = cfg;` (both used) | Eliminated (comptime only) | Materialized runtime binding; dropped at enclosing scope exit |
| `let (chosen, res) = cfg;` (`res` unused) | Eliminated (comptime only) | Materialized runtime binding; **still dropped** at enclosing scope exit |
| `let (chosen, _) = cfg;` (`_` ignored) | Eliminated (comptime only) | Residual runtime sub-pattern preserved; **dropped at end of `let` statement** |
| `let (chosen, res) if guard(res) = cfg else { return fallback(); };` | Eliminated (comptime only) | On guard failure, `res` not delivered; parent subject cleaned up on exit |

#### Exhaustive `or` Sub-Patterns and Guarded `let-else` Destructuring

Sub-patterns over fields with runtime layout may use exhaustive `or` alternatives—for example, `(chosen, (true or false))`. The sibling `chosen` keeps its explicit `comptime` identity while the runtime sub-pattern uses normal matching, binding remapping, and cleanup rules.

Structural destructuring also supports `let-else` (both unguarded and with top-level guards):

~~~flurry
fn fallback() -> bool { false }

fn require_ready(comptime config: Tuple<comptime fn() -> Type, bool>) -> bool {
    let (chosen, true) = config else { return fallback(); };
    keep(chosen, true)
}

fn accept(value: bool) -> bool { value }

fn guarded_config(comptime config: Tuple<comptime fn() -> Type, bool>) -> bool {
    let (chosen, value) if accept(value) = config else { return fallback(); };
    keep(chosen, value)
}
~~~

Normative invariants for `let-else` and guards over mixed configs:

- **Stage isolation of `else` and guards**: Obtaining `config` at compile time never turns `fallback()` or `accept(value)` into compile-time invocations. The `else` block must still diverge (`return`, `break`, etc.), and known type errors in uncalled definitions remain rejected.
- **Guard evaluation order**: The guard runs **only** after the pattern matches, and bindings are delivered to the enclosing scope **only** after the guard passes. Even if the entire subject consists exclusively of eliminable `comptime` callbacks, a guard and its exit branch can **never** be optimized away.
- **Cleanup on failure**: When pattern matching or the guard fails, candidate bindings are not delivered, guard temporaries are cleaned up at the normal call boundary, the guard is never re-evaluated, and the subject retains its cleanup responsibility (e.g., `return fallback()` evaluates the return value first, then runs exit cleanup, identically to ordinary `let-else`).
- **Definition-side ordering**: Definition checking establishes the types and stage identities of all candidate bindings *before* checking any staged dependent calls inside the guard itself, rejecting known errors even in uncalled definitions.

#### Field Guards, Sequential `and ... is ...` Computations, and `or` Value-Identity Agreement

Runtime-layout sub-patterns may also contain field-level guards, guards inside `or` alternatives, and sequential `and ... is ...` computations:

~~~flurry
fn invert(value: bool) -> bool { not value }

fn transform_config(comptime config: Tuple<comptime fn() -> Type, bool>) -> bool {
    let (chosen, (value and invert(value) is result)) = config;
    keep(chosen, result)
}
~~~

Trace the exact stage boundary in `transform_config`:

1. `config` is obtained at compile time, so `chosen` and `value` both carry completed-input evidence.
2. `invert(value)` executes at **runtime**, so `result` is strictly a **runtime** binding—attempting to pass `result` to a `comptime` parameter is rejected **at definition check time**, without waiting for a call site.
3. Conversely, subject bindings referenced inside guards and left-hand bindings of `and ... is ...` drawn directly from the original `comptime` input **retain** their completed-value evidence for dependent calls after the match succeeds. The compiler neither lifts guards to comptime nor treats right-hand computed bindings as aliases of the input.
4. Taking the address of or writing to a binding invalidates stale evidence on that storage as usual, while an independent alias copied earlier is unaffected by later writes to the original storage.

##### Exact Rules for Unified Bindings in `or` Patterns

When an `or` pattern binds the same name across multiple alternatives, two strict conditions must hold for that unified binding to carry completed-value evidence into a downstream `comptime` call:

1. **Definition-side provenance requirement**: **Every** alternative in the `or` must draw that binding directly from the original `comptime` input—never from a right-hand runtime computation. Alternative binding renamings are checked as a **simultaneous mapping**, preventing a computed runtime result from being smuggled into an input binding by swapping names across branches.
2. **Instantiation-side exact value agreement**: Once the concrete input is known, every **potentially matching** alternative must produce the **exact same value identity** for the unified binding:
   - Example (guard-dependent ambiguity): In `((flag, _) if ready) or (_, flag)` matched against `(a, b)`, if `a == true` and `b == true`, both potentially matching alternatives agree on `flag = true`, so `flag = true` is preserved. If `a == true` and `b == false`, the compiler cannot guess which alternative runtime guard `ready` will choose, so `flag` does **not** retain a completed comptime value.
   - Example (static literal exclusion): In `(true, flag, _) or (false, _, flag)` matched against `(true, x, y)`, the concrete first field `true` statically proves the second alternative `(false, _, flag)` **cannot match**, so the second alternative is excluded from agreement checking and `flag` unambiguously preserves `x`.
   - **Floating-point literal matching**: Float literals follow runtime numeric equality rules—`+0.0` equals `-0.0`, while `NaN` never matches itself.
   - **Non-interference**: This static agreement analysis never executes runtime guards, never unfolds normal-form heads, and never incorporates right-hand runtime computation results. The original pattern tree, runtime guards, failure branches, and cleanup paths remain completely intact.

| `or` Pattern Shape | Input | Surviving Candidates | Comptime Evidence for `flag`? |
|---|---|---|---|
| `((flag, _) if ready) or (_, flag)` | `(true, true)` | Both (same value `true`) | **Yes** (`true`) |
| `((flag, _) if ready) or (_, flag)` | `(true, false)` | Both (conflicting values) | **No** — cannot guess runtime guard |
| `(true, flag, _) or (false, _, flag)` | `(true, false, true)` | First only (second statically impossible) | **Yes** (`false`) |
| `(flag, _) or (x and invert(x) is flag, _)` | Any | One branch uses runtime computation | **No** — rejected at definition time |

#### Runtime-Layout `enum` Fields Preserving Variant and Payload Evidence

Runtime-layout `enum` inputs follow the same static-exclusion and agreement rules, using the actual completed variant to select the active payload position:

~~~flurry
enum Choice where T { left(T, bool), right(bool, T) }

comptime fn Pick(flag: bool) -> Type {
    if flag { bool } else { u8 }
}

fn consume_choice(comptime flag: bool, value: defer Pick(flag)) -> defer Pick(flag) {
    value
}

fn from_choice(comptime choice: Choice<bool>) -> bool {
    let (.left(flag, _) or .right(_, flag)) = choice;
    consume_choice(flag, true)
}
~~~

When `choice` is `Choice<bool>.left(true, false)`, the actual variant `.left` statically excludes `.right` from binding agreement, so `flag` unambiguously resolves to `true` and `consume_choice(true, true)` type-checks as `fn(bool) -> bool`. If `choice` were `.left(false, true)`, `Pick(false)` resolves to `u8`, rejecting the `true` argument normally. Generic nominal identity is preserved throughout; runtime enum construction, matching, guards, and payload cleanup continue via normal runtime paths; and address-taking or mutation still invalidates stale evidence.

#### Pattern Execution Order and Failure-Branch Control-Flow Sensitivity

Pattern computation executes strictly along the original pattern tree in left-to-right candidate order: if the left side fails, the right side is skipped; a failed candidate cancels its bindings; and a winning candidate delivers bindings exactly once. (This reuses existing pattern-observation call and resource restrictions and does not imply that arbitrary owning intermediate results or stage-exclusive containers with complex internal computations are universally supported; the rules above target cleanly preservable runtime sub-patterns.)

Storage invalidation caused inside a failure branch respects **reachable control flow**:

- **Diverging function exit (`return`)**: If the `else` branch unconditionally exits the current function, taking an address or mutating storage inside that `else` branch does **not** erase completed-input evidence along the surviving success path (the `else` branch itself is still checked under its mutated state).
- **Loop transfer (`break` / `continue`)**: If the `else` branch transfers control to an enclosing loop via `break` or `continue`, any invalidation performed in that branch **is** propagated to subsequent loop iterations (for `continue`) or post-loop code (for `break`), preventing later code from reusing stale compile-time values.

~~~flurry
fn touch(ptr: *bool) { ptr.* = false; }

-- Valid: the `else` branch diverges via `return`, so mutating `local_flag`
-- inside the `else` branch cannot reach the success path after `let-else`.
fn diverging_else_preserves_success(
    comptime flag: bool,
    ready: bool,
) -> bool {
    var local_flag = flag;
    let true = ready else {
        touch(local_flag.ref);
        return false;
    };
    -- Reachable only when `ready == true` (the `else` branch never ran);
    -- `local_flag` still retains its completed comptime evidence `flag`.
    choose(local_flag)
}

-- Rejected: the `else` branch executes `break`, transferring control out of
-- the loop with `local_flag` already mutated; post-loop code cannot reuse
-- the stale compile-time evidence of `local_flag`.
-- fn break_else_invalidates_post_loop(
--     comptime flag: bool,
--     ready: bool,
-- ) -> bool {
--     var local_flag = flag;
--     while true {
--         let true = ready else {
--             touch(local_flag.ref);
--             break;
--         };
--         return choose(local_flag);
--     }
--     choose(local_flag)
-- }
~~~

| Failure-Branch Exit Kind | Effect Inside Failure Branch | Effect on Success Path After `let-else` | Effect on Later Loop Iterations / Post-Loop |
|---|---|---|---|
| `return expr` (function exit) | Checked under invalidated/mutated state | Preserves completed-input evidence | Not reachable from `return` |
| `continue` (next iteration) | Checked under invalidated/mutated state | Preserves evidence within current iteration | Propagates invalidation to loop header & subsequent iterations |
| `break` (exit enclosing loop) | Checked under invalidated/mutated state | Preserves evidence within current iteration | Propagates invalidation to post-loop code |

This mechanism is strictly branch-sensitive static state tracking in the checker—never a runtime rollback of actual mutations.

---

### `comptime` Callbacks Inside Aggregates and Generic Normal-Form Signatures

#### Callbacks Embedded in Tuples, Structural Records, `struct`s, `enum`s, and `newtype`s

Named `comptime` callbacks do not need to be passed bare—they may be embedded inside tuples, structural records, nominal `struct`s, nominal `enum`s, and `newtype` wrappers. Freezing a call's compile-time inputs retains every embedded callback's declaration identity and generic arguments, while annotation preparation recursively collects all execution dependencies of those declarations.

The following example separates the compile-time type-selection policy (`Config`) from the runtime call interface (`configured`):

~~~flurry
struct Config {
    select: comptime fn() -> Type,
}

comptime fn SelectedConfig(config: Config) -> Type {
    config.select()
}

comptime fn boolean_config() -> Config {
    Config { select: Selected<bool> }
}

fn configured(
    comptime .config: Config = boolean_config(),
    comptime .alias: Config = config,
    .value: defer SelectedConfig(alias) = true,
) -> defer SelectedConfig(config) {
    value
}

fn configured_boolean() -> bool { configured() }
~~~

Trace how each step operates without duplicating work or weakening nominal identity:

1. **Default construction and aliasing**: When `configured()` omits `.config`, `boolean_config()` executes once and yields `Config { select: Selected<bool> }`. The subsequent default `.alias = config` reuses the already-obtained `Config` value without re-invoking `boolean_config()`.
2. **Deferred domain resolution**: Both `.value: defer SelectedConfig(alias)` and the return domain `-> defer SelectedConfig(config)` read the embedded `Selected<bool>` callback, recursively pull `Selected`'s declaration into the evaluation environment, and resolve both domains to `bool`.
3. **Generic aggregate producers**: Generic `struct` and `enum` producers that execute only after their own generic arguments arrive can deliver these aggregate inputs along the exact same path.
4. **Nominal verification during IIR freezing**: IIR freezing verifies the nominal declaration identity, generic type arguments, declared field layout, and active `enum` branch—it never accepts an unrelated aggregate merely because its fields have the same structural shape.
5. **`newtype` boundary verification**: Wrapping a callback-bearing representation in a `newtype` preserves both the `newtype` declaration and its representation value; wrapping and unwrapping are verified strictly against the representation declaration. See the section on `newtype` as comptime inputs in [Newtype and Typealias](../type/user-defined-types/newtype-and-typealias.md).
6. **Representation boundary**: This mechanism provides structured compile-time call-input representation. It does **not** turn named functions into arbitrary exportable plain data, and it does **not** convert captured environments, pointers, or mutable storage into immutable snapshots.

| Aggregate Kind | Preserved in Frozen Input | Rejected Mismatches |
|---|---|---|
| `Tuple<...>` | `Tuple` normal-form head, arity, recursive element identities | Wrong arity or element type |
| Structural record `{ a: ..., b: ... }` | Exact field labels, recursive field identities | Missing/extra labels or field type mismatch |
| Nominal `struct` | Nominal declaration ID, generic args, layout, field identities | Different nominal `struct` with identical fields |
| Nominal `enum` | Nominal declaration ID, generic args, active variant index, payload identities | Wrong variant index, wrong payload arity/types |
| `newtype` | `newtype` declaration ID + verified representation value | Unchecked coercion bypassing representation declaration |

#### Named `comptime` Instances as Normal-Form Inputs Across Abstract `Type` Scopes

A capture-free named `comptime` function instance—or an aggregate containing one—may also be returned from a `comptime` call and placed directly into a normal-form head inside a **generic** signature, even while the enclosing `Type` parameter is still abstract (belonging to the caller's parameter scope) and cannot yet be replaced by a concrete type:

~~~flurry
comptime fn identity(value: T) -> T where T { value }

comptime fn callback(comptime T: Type) -> comptime fn(T) -> T {
    identity<T>
}

pure comptime fn Carrier<T, action: comptime fn(T) -> T> -> Type { bool }

fn accept(comptime T: Type, value: Carrier<T, callback(T)>) -> bool { true }
~~~

Step-by-step lifecycle of `Carrier<T, callback(T)>`:

1. **Symbolic specialization preservation**: Evaluating `callback(T)` inside `accept`'s generic signature yields a value that preserves `identity`'s **declaration identity** together with the caller's **abstract `Type` binding `T`**.
2. **No ephemeral body capture**: That result deliberately does **not** capture a specialized function body compiled against an ephemeral temporary `Type` identity created during elaboration.
3. **Fresh instantiation on actual invocation**: Later, if code actually invokes that stored callback identity under a concrete `T`, the receiver runs the standard function-instantiation pipeline to obtain the concrete body and re-checks all applicable `requires` and trait constraints.
4. **No privilege escalation**: Merely holding a function signature or a runtime function identity never grants compile-time execution permission.
5. **Normal-form head preserved**: `Carrier<T, callback(T)>` remains an unexpanded normal-form type; it never collapses to `bool` despite `Carrier`'s body returning `bool`.
6. **Current scope boundary**: This path applies to capture-free named instances (including those nested inside aggregate results). Capturing closures carry their own capture environment and potentially shared state, which cannot be compressed to a bare declaration identity; restoring capturing closure environments across abstract `Type` scopes remains an unimplemented compiler capability.

~~~flurry
-- Rejected: a runtime function cannot impersonate a comptime callback inside
-- a normal-form head expecting `comptime fn(T) -> T`.
fn runtime_identity(value: T) -> T where T { value }

-- fn bad_accept(comptime T: Type, value: Carrier<T, runtime_identity<T>>) -> bool {
--     true
-- }
~~~

---

### Read-Only Closure Snapshots vs. Live Value Graphs

Compile-time closures appear in two distinct compiler pipelines that have fundamentally different persistence and sharing requirements:

1. **Frozen-evidence paths** (such as persistent type descriptions, normal-form inputs, and snapshot reconstruction), which must be reproducible and self-contained; and
2. **Live call-site evaluation paths** (such as deferred signature preparation within a single `comptime fn` call), which execute against a single live capture graph for the duration of that call.

#### Checked Read-Only Snapshot Factory and Current Boundaries

Paths requiring frozen evidence use a **checked closure reconstruction factory** rather than dumping raw interpreter memory:

- **Accepted read-only graph nodes**: The factory accepts `Type` values, `meta.List<Type>` values, built-in scalars, capture-free named `comptime` function instances, read-only closures, and tuple or structural-record graphs composed recursively from those values.
- **No simulated shared mutability**: A read-only snapshot can **never** be used to fake or approximate shared mutable state across separate evaluations.
- **Generic inference and live graphs**: During generic inference, the compiler already retains live closure graphs for explicit inputs, defaults, and positional collections whose domains are already formed; parameters with still-pending domains and unresolved declaration type arguments wait until their prerequisites settle.
- **Ongoing wiring and resource boundaries**:
  - The corresponding live-graph path for explicit `comptime` parameters on **runtime** functions still requires further compiler wiring.
  - Captures involving pointers or user-defined resources continue to enforce their own delivery and memory protocols—supporting closure state never waives resource or memory checks.

#### Unpacking Computed Tuple Packs with Live Closures

When a `comptime fn` call unpacks a computed tuple pack containing capturing closures, deferred type annotations directly consume the pack's **already-completed live value**:

~~~flurry
comptime fn selector_packet() -> Tuple<Selector, bool> {
    (make_selector(bool), true)
}

const from_packet = keep_selected(...selector_packet());
~~~

Key guarantees when unpacking live-closure packs:

1. **Single producer evaluation**: `selector_packet()` executes **exactly once**. The compiler never re-evaluates the producer simply because a deferred annotation depends on one of the pack's fields.
2. **Whole-packet sharing preserved**: When delivering the unpacked arguments to the final function body, all sharing relationships across the entire pack remain intact—including fields that were never touched during type-annotation evaluation.
3. **Frozen-path boundary unchanged**: Any other path that demands frozen evidence still enforces the strict read-only snapshot rules.

#### Nested Closure Wrappers and Scoped Read-Only Analysis

A closure may capture another closure, creating a multi-level capture graph:

~~~flurry
typealias WrappedSelector = %{inner: Selector} comptime fn() -> Type;

comptime fn wrap_selector(inner: Selector) -> WrappedSelector {
    || inner()
}

comptime fn keep_wrapped(
    select: WrappedSelector,
    value: defer select(),
) -> defer select() {
    value
}

const wrapped = keep_wrapped(wrap_selector(make_selector(bool)), true);
~~~

Three rules govern nested closures across live and frozen paths:

1. **Live-path state preservation**: On live call-site paths (`keep_wrapped`), passing `WrappedSelector` preserves the live state of `inner` seamlessly through every wrapper layer.
2. **Transitive read-only check on frozen paths**: On paths requiring frozen evidence, checking only that the outer closure (`wrap_selector`) does not mutate its own `inner` binding is **not sufficient** to prove the whole capture graph is read-only. If `inner` itself mutates its own captured state, the wrapped graph is **rejected** as a read-only snapshot.
3. **Nested named generic instances**: If a nested capture graph contains a specialized named generic `comptime` function instance (e.g., `SelectFixed<T>`), the frozen representation preserves all specialization arguments and verifies that those arguments are valid in the current type scope rather than storing only a bare declaration identity.

##### Scoped Read-Only Analysis for Fresh Local Closures

The read-only analyzer on frozen paths partitions variables **by closure environment scope** rather than blindly forbidding all mutable bindings inside a closure's syntax tree:

- **Fresh local state is permitted**: If an outer read-only closure constructs a brand-new local closure on every call—for example, a fresh local counter used internally to compute a pure result—mutations to that freshly allocated local closure's own captures are **not** misclassified as mutations of the outer closure's captured environment.
- **No blind skipping of nested constructs**: Capture initializers, default argument expressions, and effect handler branches inside the outer closure are **always** inspected by the read-only checker; the analyzer never skips nested control flow wholesale.
- **Every pre-existing captured closure is checked**: Every closure already residing inside the capture graph undergoes complete, recursive read-only environment verification.

~~~flurry
-- Valid on a frozen read-only path: outer closure mutates no outer captures;
-- each invocation creates a fresh local closure with its own local counter.
comptime fn make_pure_local_counter(T: Type) -> %{T: Type} comptime fn() -> Type {
    || {
        var steps = 0;
        let bump = || {
            steps = steps + 1;
            steps
        };
        let _ = bump();
        T
    }
}

-- Rejected on a frozen read-only path: outer closure reads `inner` without
-- rebinding it, but `inner` itself mutates its own captured `flag`.
comptime fn make_mutating_inner() -> %{flag: bool} comptime fn() -> Type {
    var flag = false;
    || {
        flag = not flag;
        if flag { bool } else { u8 }
    }
}
~~~

#### Generic Declaration `Type` Parameters in Read-Only Capture Graphs

A generic `comptime fn` may pass its own declaration-scoped `Type` parameter `T` into a closure that enters a read-only capture graph:

~~~flurry
comptime fn forward_selected(value: T) -> T where T {
    keep_selected(make_selector(T), value)
}

const forwarded = forward_selected<bool>(true);
~~~

How the snapshot factory handles abstract declaration `Type` bindings safely:

1. **Explicit parameterization instead of closed constants**: The snapshot factory lists every captured stable `Type` binding (`T`) as an **explicit parameter** of the reconstruction template and substitutes concrete `Type` arguments at each instantiation (`forward_selected<bool>`, `forward_selected<u8>`). It never pretends an abstract `T` is an un-scoped closed constant.
2. **Composable through wrappers and packs**: The same generic body works across multiple distinct `Type` arguments, and `make_selector(T)` can be wrapped in another closure or unpacked from a tuple pack without losing `T`'s binding.
3. **Preserved caller type premises**: When restoring deferred annotations, the abstract `Type` identity carried by the input retains all type premises already established in the caller's `where` clause—so a `requires` check inside the closure can legitimately rely on valid declaration premises from the enclosing generic function.
4. **No relaxation of checking**: Caller constraints remain strictly enforced, and definition-side checking on unknown inputs is never weakened.
5. **Stable bindings only, closed module exports**: Only **stable declaration bindings** (and explicit substitutions) are stored—never active type-inference variables. Exporting a top-level module `const` still requires a completely closed value boundary with no free type variables.

---

### Stateful Live Selectors, Live Defaults, Variadic Collections, and Interleaved Generic Inference

#### Stateful Alternating Selectors Across Parameter and Return Annotations

Because a live capturing closure preserves its mutable capture graph across all deferred annotations within a single `comptime fn` call, invoking the same selector in two different annotation positions can legitimately yield **two different types**:

~~~flurry
typealias AlternatingSelector = %{flag: bool} comptime fn() -> Type;

comptime fn alternating_selector() -> AlternatingSelector {
    var flag = false;
    || {
        flag = not flag;
        if flag { bool } else { u8 }
    }
}

comptime fn choose(
    select: AlternatingSelector,
    value: defer select(),
) -> defer select() {
    7
}

-- Parameter domain calls `select()` first -> `bool`;
-- Return domain calls `select()` second -> `u8`.
const chosen = choose(alternating_selector(), true);
~~~

Exact execution timeline of `choose(alternating_selector(), true)`:

| Step | Action | `flag` Before | `flag` After | Produced Value / Domain |
|---|---|---|---|---|
| 1 | Evaluate `alternating_selector()` | — | `false` | Live closure `select` |
| 2 | Form parameter domain `value: defer select()` | `false` | `true` | `bool` |
| 3 | Check & prepare argument `true` against formed domain `bool` | `true` | `true` | `value = true` (domain is **not** re-evaluated) |
| 4 | Form return domain `-> defer select()` | `true` | `false` | `u8` |
| 5 | Invoke `choose` body with live `select` and `value = true` | `false` | `false` | Returns `7: u8` |
| 6 | *(If body calls `select()` a 3rd time)* | `false` | `true` | `bool` |

Critical invariants enforced by this timeline:

1. **No duplicate annotation execution**: Once `value`'s parameter domain has been formed (`bool`), preparing `value`'s delivery checks `true` against that cached domain without re-invoking `select()`.
2. **State continuity into body**: The function body receives the live `select` closure holding its exact post-annotation state (`flag == false`); if the body invokes `select()` a third time, `flag` flips back to `true` and `select()` returns `bool`.
3. **Concrete formed signature in instance identity**: Even though the live closure `select` has no frozen symbolic representation, the concrete signature formed for the call (`(AlternatingSelector, bool) -> u8`) participates in the instance identity. A subsequent call whose live selector yields `(AlternatingSelector, u8) -> bool` must never erroneously reuse the cached `(AlternatingSelector, bool) -> u8` instance.

~~~flurry
-- Example demonstrating state continuity into the body:
comptime fn observe_third(
    select: AlternatingSelector,
    value: defer select(),
) -> defer select() {
    -- 1st call formed `value: bool`, 2nd call formed return `u8`.
    -- A 3rd call here sees `flag == false -> true` and returns `bool`.
    let third_type: Type = select();
    let _: third_type = value;
    7
}

const observed = observe_third(alternating_selector(), true);

-- Rejected: the 2nd annotation yields `u8`, so returning `true` fails type checking.
-- comptime fn bad_choose(
--     select: AlternatingSelector,
--     value: defer select(),
-- ) -> defer select() {
--     true
-- }
-- const bad_chosen = bad_choose(alternating_selector(), true);
~~~

#### Live Closures in Default Parameter Expressions

When an ordinary `comptime fn` call must evaluate default parameters before forming its deferred signature, those default expressions may themselves construct, return, or capture live closures:

~~~flurry
comptime fn choose_default(
    .select: AlternatingSelector = alternating_selector(),
    .value: defer select() = true,
) -> defer select() {
    7
}

const with_default = choose_default();
const with_explicit = choose_default(.select = alternating_selector());
~~~

Rules governing live closures in default parameter evaluation:

1. **Single default construction**: In `choose_default()`, the omitted `.select` default constructs `alternating_selector()` **exactly once**. The parameter domain of `.value` invokes that live closure first (`bool`, matching `= true`), and the return domain invokes the exact same live closure second (`u8`, matching `7`).
2. **Shared state across chained defaults**: A later default expression may either return an earlier closure directly (`.alias = select`) or construct a new closure capturing that earlier closure (`.wrapped = || select()`); both forms preserve the underlying shared capture state.
3. **Direct delivery without re-evaluation**: Once a default parameter has been evaluated during signature preparation, that completed live value is delivered directly to the function body. The compiler never re-executes the default expression at final invocation, nor moves its shared graph into a disconnected fresh environment that loses visibility of the original bindings.
4. **Strict declaration order even for signature-unused defaults**: Omitted defaults always execute strictly in **declaration order**. Even if an earlier omitted default does not participate in type/signature computation, its effects (such as mutating a shared closure captured from an earlier explicit parameter, or failing a `requires` contract) **still occur before** any later default needed by signature computation.
5. **Explicit override skips default**: Supplying `.select = alternating_selector()` explicitly skips the default expression for `.select` completely.
6. **Whole-call graph sharing**: At final delivery, defaults, explicit arguments, and unpacked pack fields all retain one unified shared capture graph—including indirect references where a default closure captures an inner closure that itself holds a field from an unpacked pack.

~~~flurry
-- Declaration-order side effect of an earlier default that is NOT read by the signature:
comptime fn advance_before_return(
    select: AlternatingSelector,
    .ignored_bump: Type = select(),     -- 1st call: `flag` false -> true (`bool`)
    .value: defer select() = 7,         -- 2nd call: `flag` true -> false (`u8`)
) -> defer select() {                   -- 3rd call: `flag` false -> true (`bool`)
    let _ = ignored_bump;
    let _ = value;
    true
}

-- Even though `ignored_bump` is unused by any type annotation, it MUST run
-- before `.value`'s deferred domain, leaving `u8` for `.value` and `bool` for return.
const advanced = advance_before_return(alternating_selector());
~~~

#### Live Closure Graphs in Variadic Positional Collections

Variadic positional collections (`...selectors: Tuple<...>`) can hold live closure graphs while preserving exact element-level aliasing and distinctness:

~~~flurry
comptime fn selector_pair() -> Tuple<AlternatingSelector, AlternatingSelector> {
    let select = alternating_selector();
    (select, select)
}

comptime fn SelectFirst(
    selectors: Tuple<AlternatingSelector, AlternatingSelector>,
) -> Type {
    let (first, second) = selectors;
    first()
}

comptime fn SelectSecond(
    selectors: Tuple<AlternatingSelector, AlternatingSelector>,
) -> Type {
    let (first, second) = selectors;
    second()
}

comptime fn collect_choice(
    ...selectors: Tuple<AlternatingSelector, AlternatingSelector>,
    .value: defer SelectFirst(selectors) = true,
) -> defer SelectSecond(selectors) {
    7
}

const collected_choice = collect_choice(...selector_pair());
~~~

Trace why `collected_choice` succeeds with `value: bool` and return type `u8`:

1. `selector_pair()` binds one `select = alternating_selector()` and returns `(select, select)` where both tuple elements alias the **same** live capture cell `flag`.
2. `SelectFirst(selectors)` calls `first()`, flipping `flag` from `false` to `true` and returning `bool` (matching `.value = true`).
3. `SelectSecond(selectors)` calls `second()`, which sees `flag == true`, flips it to `false`, and returns `u8` (matching `7`).

Now contrast this with two **independent** producers:

~~~flurry
comptime fn independent_pair() -> Tuple<AlternatingSelector, AlternatingSelector> {
    (alternating_selector(), alternating_selector())
}

-- Rejected: `first` and `second` have independent capture cells!
-- `SelectFirst` flips cell #1 (`false -> true`, returning `bool`),
-- `SelectSecond` flips cell #2 (`false -> true`, also returning `bool`),
-- so returning `7` fails against return type `bool`.
-- const independent_choice = collect_choice(...independent_pair());
~~~

Key guarantees for variadic live collections:

- **Per-element value identity**: Collecting elements never merges two independent producer calls merely because they have identical closure bodies and identical initial capture values (`flag = false`).
- **Aliasing through defaults and unread fields**: A default parameter returning the collected tuple preserves all internal aliasing; sharing also spans fixed parameters and unread nested fields of an unpacked pack.
- **Strict source order for interleaved arguments**: Collected elements and interleaved named arguments always evaluate in exact source order; an error or contract failure in an intermediate named argument cannot be skipped to finish a collection early.
- **Empty collections with dependent domains**: An empty variadic collection executes no element producers, yet its own dependent domain still forms at its exact **declaration-order position**—neither pulled ahead prematurely nor executed twice.
- **Normal-form head invariance**: Collected tuples retain their original `Tuple` type identity; none of these live-graph delivery rules modify the normal-form head rules of `Tuple`.

#### Interleaving Generic Inference with Live Argument Preparation

Generic type-parameter inference (`where T`) and live-argument preparation can interleave smoothly within a single `comptime fn` call:

~~~flurry
comptime fn inferred_choice(
    select: AlternatingSelector,
    value: defer select(),
    marker: T,
) -> defer select() where T {
    7
}

const inferred_choice_result = inferred_choice(alternating_selector(), true, false);
~~~

Step-by-step interleaved resolution of `inferred_choice(alternating_selector(), true, false)`:

| Step | Inference State (`T`) | Action Taken |
|---|---|---|
| 1 | Unresolved | `select`'s domain (`AlternatingSelector`) is already formed and does **not** depend on `T`; prepare `select = alternating_selector()` immediately |
| 2 | Unresolved | Evaluate `value`'s deferred domain `select()` -> `bool`; check `true` against `bool` |
| 3 | `T = bool` | Check `marker: T` against argument `false`, inferring `T = bool` |
| 4 | `T = bool` | Evaluate deferred return domain `select()` -> `u8` using the **same** live `select` |
| 5 | `T = bool` | Invoke `inferred_choice<bool>` body reusing the already-prepared live graph and formed domains—never re-running `alternating_selector()` or either deferred annotation |

The same interleaving rules apply to defaults, positional collections, and shared packet references.

##### Waiting on Unresolved Declaration Type Arguments

Conversely, when a default expression itself depends on a not-yet-resolved declaration type argument `T`, evaluation **must wait** rather than proceeding with an incomplete type:

~~~flurry
comptime fn inferred_default_selector(
    marker: T,
    .select: Selector = make_selector(T),
    .after_select: Type = select(),
    .value: defer after_select = true,
) -> defer after_select where T {
    value
}

const inferred_default_result = inferred_default_selector(false);
~~~

Strict waiting invariants:

1. **No premature capture of unknown `T`**: Because `.select`'s default `make_selector(T)` depends on `T`, it waits until `T` is inferred from `marker` (`T = bool`). The compiler never delivers an unresolved `T` as a completed closure capture.
2. **No skipping past a waiting default**: Subsequent omitted defaults (such as `.after_select` or any unrelated later omitted default) **cannot jump ahead** of a waiting default item—declaration-order execution is preserved strictly.
3. **Per-call isolation of prepared state**: The call-preparation object holds state belonging **exclusively to one single call**. Reusing a previously checked or cached function instance never shares or leaks call-preparation state from one call site to another.

---

### Consolidated Reference Matrices

#### Staging, Supply, and Evaluation Summary

| Construct | Evaluation Stage | Evaluation Order | Normal-Form Head Unfolded? | Runtime ABI Slot? |
|---|---|---|---|---|
| `where T` / `where T :- A + B` | Compile time | Declaration order (clauses first) | Never | No |
| `where n: usize` / `where cfg: Config` | Compile time | Explicit source order, then defaults in decl order | Never | No (constants reconstructed before IIR) |
| `comptime x: T` on runtime `fn` | Compile time | Explicit source order, then defaults in decl order | Never | No (eliminated after specialization) |
| `quote x: lift T` / `implicit quote` | Compile-time symbol / runtime object | Code/binding captured without reading runtime value | Never | Only runtime bindings referenced by expanded code |
| Ordinary runtime parameter `x: T` | Runtime | Explicit source order, then defaults in decl order | Never | Yes |
| `comptime fn F(...) -> Type` | Compile time | Call executes body to yield `Type` | Does not unfold inner heads | No |
| `pure comptime fn F<...> -> Type` | Compile time (head preserved) | Arguments evaluated in source order; body **not** run | **Never** (`F<T> != T`) | No |
| `defer TypeExpr` on parameter / return | Compile time (call-site) | Waits until dependencies arrive, then evaluated once | Never | Replaced by formed concrete domain |

#### Live Value Graph vs. Frozen Evidence Boundary

| Value / Feature | Live Call-Site `comptime fn` Preparation | Frozen Evidence / Normal-Form / IIR Input |
|---|---|---|
| `Type`, `meta.List<Type>`, built-in scalars | Supported | Supported |
| Closed nominal `struct` / `enum` / `newtype` | Supported | Supported (nominal ID + generic args + layout checked; lazy enum variant check) |
| Capture-free named `comptime fn` & specialized `F<T>` | Supported | Supported (declaration ID + specialization args; full `requires` re-check on call) |
| Read-only capturing `comptime` closure (incl. generic `Type` param `T`) | Supported | Supported via checked read-only snapshot factory (explicit `T` params; transitive & scoped read-only check) |
| Mutating / shared-state capturing `comptime` closure | Supported (single-call shared graph preserved across annotations, defaults, packs, collections, body) | **Rejected** — snapshots never simulate shared mutable state |
| Capturing closures across abstract `Type` scopes in generic NF heads | N/A | **Not yet implemented** (only capture-free named instances connected) |
| Live-closure graphs for explicit `comptime` params on **runtime** `fn` | **Not yet wired** (named callbacks & closed aggregates supported) | **Rejected** for mutable closures |
| Runtime `fn` or runtime closure as `comptime` callback | **Rejected** (stage mismatch) | **Rejected** (stage mismatch) |
| Pointers / active runtime environments wrapped in `struct`/`enum` | Subject to delivery & memory protocols | **Rejected** — cannot cross stage boundary |

#### Quick Rejection Reference

The table below summarizes the key error boundaries specified across this chapter so diagnostics remain consistent and predictable:

| Rejected Pattern | Reason / Normative Rule |
|---|---|
| `configured_choice(4, 9, .use_first = runtime_bool)` | Named override does not waive `comptime` stage requirement |
| `TaggedBox<bool, 42>.constant_one` | Inherited value-parameter domains are checked eagerly before cache lookup even if the body never reads `tag` |
| `let f: fn(u8) -> u8 = identity<[bool]>` | Distinct clause instances preserve distinct domains |
| `let f: fn(u32) -> u32 = guarded_fn` (where `guarded_fn` has `requires x > 0`) | Plain function types do not carry preconditions; contract-stripping conversions are rejected |
| `let f: fn(u8) -> u8 = defaulted` (where default `.Es = [bool]`) | Defaults are never speculatively rewritten to match contextual expected type |
| `CopiedPack<bool, true, u8, .Es = [u32]>` | Item-by-item variadic collection cannot mix with complete `.Es = ...` supply |
| `Pack<T, ...(bool, u8)>` or `Pack<T, ...()>` | `Type`-value tuples cannot substitute for `meta.List<Type>` in variadic tail |
| `Pack<...unknown_arity_pack(), bool>` | Compiler never guesses prefix/tail split when prefix pack arity is unknown |
| `let n: Identity<u32> = 9` (normal-form head `Identity<T>`) | Normal-form head never unfolds its body to equate `Identity<T>` with `T` |
| `fn bad_dup(x: T) -> Tuple<T, T> where T { (x, x) }` | Definition-side checking requires `T :- Copy`; never defers to speculative instantiation |
| `let (chosen, (v and invert(v) is r)) = cfg; use_comptime(r)` | Right-hand `and ... is ...` runtime computation cannot enter `comptime`; rejected at definition time |
| `let ((flag, _) if ready) or (_, flag) = (true, false); use_comptime(flag)` | Potentially matching `or` candidates disagree on value identity (`true` vs `false`) |
| `var c = settings; c.enabled = false; choose(c.enabled)` | Runtime write or address escape invalidates prior comptime-value evidence |
| `Carrier<T, runtime_identity<T>>` | Runtime function identity cannot impersonate `comptime fn` |
| Passing `make_mutating_inner()` wrapped in `wrap_selector` to frozen path | Transitive read-only check rejects mutating inner closure even when outer wrapper is read-only |
