# Function Values and Higher-Order Interfaces

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/higher-order-functions.md)

## Introduction

A higher-order function delegates part of its computation to another callable value supplied as an argument, returned as a result, or stored in a data structure. In a language with deterministic resource management and reachability checking, a higher-order interface must express more than parameter and return types alone: it must also specify what capture environment the callback requires, how many times or under what conditions the callback may be invoked, whether argument dependencies may escape, and how effects and return views flow across the call boundary.

A callback passed to a higher-order function may have no captures at all, or it may hold local state and resource responsibilities inside a closure environment. Interfaces intended to accept both should preserve an explicit environment parameter rather than erasing the environment or forcing heap allocation.

## Syntax

```text
fn_type -> pure? comptime? inline? (unsafe | spec | verified)? fn(parameter_type*) (-> expr)?
    | pure comptime fn<parameter_type*> (-> expr)?
closure_type -> %closure_context expr
closure_context -> expr | { environment_binding* }
environment_binding -> id : expr (= expr)?
type_bound_decl_clause -> id : expr
lambda_param -> lambda parameter
```

Environment parameters are declared in a `where` clause using `c: Type.vars.Closure`.

### Right-Associativity of `->`

In function types, the return arrow `->` is **right-associative**:

- `fn() -> fn() -> bool` means a zero-argument function that returns a function value of type `fn() -> bool`, i.e., `fn() -> (fn() -> bool)`.
- `comptime fn` types obey the exact same grouping rule.
- Parentheses may always be used to delimit nested type expressions explicitly (for example, `fn(fn() -> bool) -> u32` versus `fn() -> (fn() -> bool)`).

### Normal-Form Callable Types (`pure comptime fn<...> -> Type`)

The form `pure comptime fn<...> -> Type` describes a **normal-form callable** (a type constructor / normal-form head). Its angle-bracket input list is part of the callable's type and CANNOT be rewritten into a parenthesized ordinary `comptime fn(...)` type.

In the centralized binding layer of the built-in packages, `Tuple` is declared using this exact form:

```flurry
pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;
```

Key rules governing normal-form callable types:

1. **Sequential dependent scope**: Named inputs enter scope in declaration order so later inputs and the result type may refer to earlier bindings. Nested function types introduce their own inner parameter scopes.
2. **Full type-system transport**: Syntax, HIR, and `SemanticPool`/FCU type representations support dependent parameter substitution, structural type identity comparison, and returning or transporting normal-form callable types as comptime `Type` values.
3. **Stage restriction**: A normal-form callable type CANNOT appear as a runtime function parameter or as a runtime binding inside a `quote` context.
4. **First-class heads and aliases**: A source-defined normal-form head can be taken as a callable value, returned from a `comptime fn`, stored in a `const` binding, and subsequently applied through that `const` alias. Aliases preserve the original head's identity, formation constraints, and variadic collection position.
5. **No parenthesized body execution**: Ordinary parenthesized calls (`head(...)`) CANNOT invoke or unfold the body of a normal-form head.
6. **Dynamic comptime callees**: Local values, function parameters, and arbitrary comptime expressions may serve as normal-form callees. Evaluation follows a strict order:
   - Evaluate the callee expression **once** first.
   - Evaluate the angle-bracket arguments in source order next.
   - Check the selected head's formation constraints and construct the normal-form type retaining that selected head's identity.

```flurry
pure comptime fn Identity<T> -> Type { T }
pure comptime fn Alternate<T> -> Type { T }

comptime fn select(flag: bool) -> pure comptime fn<Type> -> Type {
    if flag { Identity } else { Alternate }
}

comptime fn Make(flag: bool, input: Type) -> Type {
    const factory = select(flag);
    factory<input>
}
```

In `Make`, the local `const factory` is initialized during the concrete invocation of `Make`; it is NOT eagerly evaluated during elaboration merely to guess the head statically. Notice also that `Make(true, u32)` produces `Identity<u32>` while `Make(false, u32)` produces `Alternate<u32>`—distinct normal-form types even though both bodies return `T`.

#### Step-by-Step Trace of Dynamic Normal-Form Application

For `Make(true, u32)`:
1. `select(true)` runs at comptime and yields the first-class normal-form head `Identity`.
2. `const factory` binds that callable value inside this invocation of `Make`.
3. Evaluating `factory<input>`:
   - Evaluates the callee `factory` once (`Identity`).
   - Evaluates `<input>` in source order (`u32`).
   - Verifies `Identity`'s formation constraints against `u32`.
   - Constructs the normal-form type `Identity<u32>` preserving `Identity`'s head identity without unfolding its body.

**Current implementation scope for dynamic normal-form callees**:
- Supported: positional arguments, dependent inputs, trailing item-by-item variadic collection, and single full-collection spreads.
- Not yet wired: named argument entries and mixed spreads on dynamic normal-form callees.
- Built-in `Tuple` and `meta.List` use built-in `const` bindings; their aliases and dynamic applications preserve their respective declaration identities without fabricating synthetic source function bodies.

#### Comparison of Callable Function Kinds

| Property | `fn(P) -> R` | `comptime fn(P) -> R` | `pure comptime fn<P> -> Type` |
|---|---|---|---|
| Evaluation stage | Runtime (or constant-folded without changing semantics) | Compile time (mandatory) | Compile time type-constructor application |
| Application syntax | `f(args...)` | `f(args...)` | `F<args...>` |
| Body unfolding on application | Executes body at runtime | Evaluates body at comptime to produce value | **Does NOT unfold body**; preserves normal-form head identity |
| Allowed as runtime parameter | Yes | No | No |
| Allowed in `quote` runtime context | Yes | No | No |
| Dynamic callee expression | Runtime function value | Comptime function value | Comptime normal-form callable value |

The following standalone rejections illustrate the strict boundary around normal-form callable types:

```flurry
pure comptime fn Identity<T> -> Type { T }

-- Rejected: parenthesized call cannot invoke a normal-form head.
comptime fn bad_paren_call() -> Type {
    Identity(u32)
}

-- Rejected: a normal-form callable type cannot be used as a runtime parameter.
fn bad_runtime_param(ctor: pure comptime fn<Type> -> Type) -> u32 {
    0
}
```

## Formal Definition

### Plain Function Values

A plain `fn(...) -> R` target accepts callable values that have a compatible signature and require **no** non-empty environment:

- Top-level functions and non-capturing lambdas (via empty-environment elimination `%{} F ≡ F`) fit a plain `fn` target directly.
- A capturing lambda CANNOT implicitly convert to a plain `fn` target. The compiler MUST NOT secretly allocate a heap box or trampoline to conceal a non-empty environment.

#### Representation and Evaluation Independence

- **ABI-determined representation**: The concrete representation of a plain function value is determined by its legal ABI and backend lowering. Having no capture environment does NOT guarantee that every function kind shares the exact same machine-pointer representation.
- **Acquisition vs. invocation**: Obtaining a function value and calling it are distinct operations. Selecting between two compatible plain functions with a runtime `if` expression produces a runtime function value; the runtime branch does not promote the function into a `comptime fn`.
- **Distinct entities**: A function declaration name, a runtime function value referencing it, and the result of calling that function value are three distinct semantic entities even though they refer to the same source definition.

### Dependent Function Types

Explicit `comptime Type` inputs in a function type can be referenced by subsequent parameter types and by the return type:

```flurry
typealias IdentityCallback = fn(comptime T: Type, value: T) -> T;

fn keep(comptime T: Type, value: T) -> T { value }

fn example() -> bool {
    let callback: IdentityCallback = keep;
    callback(bool, true)
}
```

#### Scoping and Identity Rules for Dependent Function Types

1. **Local parameter scope**: Parameter names belong strictly to the signature's local scope and bind sequentially left-to-right. Names do not leak outside the signature.
2. **Nesting and shadowing**: A nested function type may reference parameters from an enclosing function type or shadow them with its own parameter of the same name.
3. **Alpha-equivalence**: Once formed into a semantic type, parameter names are abstracted into positional binding levels, so consistent alpha-renaming (`fn(comptime A: Type, x: A) -> A` vs. `fn(comptime B: Type, y: B) -> B`) preserves exact type identity.
4. **Comptime function types**: `comptime fn` types obey identical parameter-binding rules while preserving their comptime stage.
5. **Comptime values in normal-form arguments**: Explicit comptime value inputs may appear as normal-form arguments in later parameter or return types—for example, `fn(comptime flag: bool, value: Tagged<flag>) -> Tagged<flag>`. This preserves both the head `Tagged` and its dependency on `flag` without unfolding `Tagged`'s body. A value parameter's domain may depend on an earlier `Type` input; when a nested function type references an outer value parameter, both the value and its domain are interpreted at the original binding level.

**Current compiler integration boundary**: The compiler currently wires `Type` dependencies, passing explicit comptime values into normal-form arguments, named positional parameters, and calls through both plain and comptime function values. Ordinary runtime inputs CANNOT act as static `Type` or comptime value evidence. Arbitrary dependent value computation inside function types, as well as optional/implicit parameter protocols on first-class function types, require independent wiring and are not implicitly enabled by named parameter syntax.

The following example illustrates explicit comptime value parameters flowing into a normal-form type argument and alpha-equivalence across parameter names:

```flurry
pure comptime fn Tagged<flag: bool> -> Type {
    u32
}

typealias TaggedTransformA = fn(comptime flag: bool, value: Tagged<flag>) -> Tagged<flag>;
typealias TaggedTransformB = fn(comptime active: bool, input: Tagged<active>) -> Tagged<active>;

fn pass_tagged(comptime flag: bool, value: Tagged<flag>) -> Tagged<flag> {
    value
}

fn check_alpha_equiv(input: Tagged<true>) -> Tagged<true> {
    let f: TaggedTransformA = pass_tagged;
    let g: TaggedTransformB = f;
    g(true, input)
}
```

Here `TaggedTransformA` and `TaggedTransformB` denote the exact same semantic type because their parameter names abstract to identical binding levels, and `Tagged<flag>` preserves the `Tagged` normal-form head rather than unfolding to `u32`.

By contrast, passing a runtime boolean where a `comptime bool` is required is rejected:

```flurry
-- Rejected: runtime `flag` cannot satisfy a `comptime bool` parameter.
fn bad_runtime_to_comptime(flag: bool, input: Tagged<true>) -> Tagged<true> {
    let f: TaggedTransformA = pass_tagged;
    f(flag, input)
}
```

### Environment Parameterization

Environment parameterization allows a single higher-order function signature to accept both capturing and non-capturing callbacks without type erasure or implicit heap allocation:

```flurry
fn map_once(value: u32, action: %c fn(u32) -> u32) -> u32
where c: Type.vars.Closure
```

- `%c fn(...) -> R` preserves the callback's concrete environment `c`.
- `c` may instantiate to the empty environment `%{}` (for plain functions or non-capturing lambdas) or to a concrete environment containing captures and their dependencies.
- Whenever a value of type `%c fn(...) -> R` is passed, returned, or stored, its real runtime environment and resource responsibilities MUST be delivered alongside its code entry.

#### Type Identity and User-`impl` Restrictions

- **No creation-site nominal types**: Neither the textual body of a lambda nor ordinary numeric values stored in its environment mint a unique nominal closure type. Type equivalence compares the body signature, qualifiers, environment structure, binding relationships, and type-relevant dependencies.
- **No user `impl` on embedded-layer types**: Closures (`%c F`), CMTT code types, and reachability types belong to the language's embedded semantic layer. User code CANNOT write `impl` blocks for them to define arbitrary operations, and blanket generic `impl` blocks (`impl Foo for T where T`) CANNOT bypass this subject-eligibility rule. Language-provided invocation and resource semantics require no per-lambda `impl`.

```flurry
trait Describe {
    fn tag(*self) -> u32;
}

-- Rejected: closure types belong to the embedded semantic layer and are ineligible
-- as targets of user-defined impl blocks.
impl Describe for %c fn(u32) -> u32 where c: Type.vars.Closure {
    fn tag(*self) -> u32 { 0 }
}
```

### Contract Preservation

Substitutability for higher-order values obeys standard behavioral subtyping together with Flurry's resource and reachability rules:

- A callback supplied to an interface MUST NOT strengthen preconditions beyond what the caller guarantees.
- It MUST NOT weaken promised postconditions.
- It MUST NOT exceed the permitted effect row, error row, or environment requirements.
- A read-only callback and a capture-consuming callback CANNOT be treated as interchangeable for repeated invocation merely because they share identical parameter and return types.

How a higher-order function uses its callback—whether it stores the callback, invokes it once or in a loop, invokes it conditionally, or propagates return dependencies—directly governs resource checking:
- When a body is locally visible, existing flow-sensitive analysis checks the actual path behavior.
- Across public or opaque interface boundaries, checking relies strictly on delivered contracts. An interface never assumes that an arbitrary callback does not escape or can be invoked infinitely many times.

#### `requires repeatable(f)`

Public interfaces use `requires repeatable(f)` to require the caller to prove that callback `f` preserves all capture responsibilities needed for its next invocation after **every** normal return and **every** error return:

```flurry
pub fn twice(f: %c fn() -> u32) -> u32
where c: Type.vars.Closure, requires repeatable(f)
{
    f() + f()
}
```

Normative properties of `repeatable(f)`:
1. **Value-level obligation**: The predicate constrains the specific callable value `f`. When passing a closure, **every** exit path of that closure must preserve its captures—even an error-return path that moves a capture out violates `repeatable(f)`.
2. **Forwarding opaque callbacks**: Forwarding an opaque callback `g` into a function requiring `repeatable(f)` requires proving `repeatable(g)` at the forwarding site.
3. **No obligation-dropping conversion**: Converting a function that has preconditions into a function value whose type cannot express those preconditions would silently drop call obligations and is therefore rejected.
4. **Exact scope (what `repeatable` does NOT grant)**:
   - Does NOT grant `Copy` or `Clone` on `f`.
   - Does NOT guarantee that `f` or its arguments do not escape.
   - Does NOT guarantee purity (a repeatable callback may still mutate external state via captured pointers).
   - Moving `f` still transfers ownership of `f`.
   - Cannot be derived from `Once` or from having an identical `fn` signature.

#### `requires nonescaping_args(f)`

`requires nonescaping_args(f)` independently constrains the dependencies carried by the arguments of each call to `f`:

- Neither the normal return value, nor any error return, nor `f`'s capture environment, nor external memory may retain dependencies carried by the call's arguments.
- The callback may still read (or write, if permitted by memory contracts) through those arguments during the call.

```flurry
pub fn inspect(f: %c fn(*u32) -> u32) -> u32
where c: Type.vars.Closure, requires nonescaping_args(f)
{
    var x = 42u32;
    f(x.ref)
}
```

Here `inspect` safely lends a pointer to its stack-local variable `x`, because callers are prevented from passing a closure that stashes `x.ref` into a captured slot or global storage.

Notice the independence of these obligations:
- `nonescaping_args(f)` does NOT prevent `inspect` from storing `f` itself.
- `nonescaping_args(f)` does NOT authorize invoking `f` more than once.
- A loop that repeatedly passes a local address to the same callback MUST declare and verify **both** `requires repeatable(f)` and `requires nonescaping_args(f)`.

#### `requires returns_only(f)`

`requires returns_only(f)` relaxes `nonescaping_args(f)` to allow argument dependencies to exit strictly along the callback's declared return paths:

- Normal and error exits must each obey their declared reachability upper bounds.
- The callback MUST NOT retain argument dependencies in its capture environment or in external storage.
- The caller still verifies borrow origins and lifetimes on the received return value, and wrapper functions must declare their own output reachability dependencies.

```flurry
pub fn relay(p: *i32, f: %c fn(*i32) -> *i32) -> &p &f *i32
where
    c: Type.vars.Closure,
    requires returns_only(f),
{
    f(p)
}
```

#### Relationship Between Callback Predicates

| Predicate | Allows Repeated Calls? | Allows Arg Dep in Return/Error? | Allows Arg Dep in Env / External Store? | Implies |
|---|---|---|---|---|
| `repeatable(f)` | Yes | Unrestricted by this predicate | Unrestricted by this predicate | — |
| `nonescaping_args(f)` | No (independent) | No | No | `returns_only(f)` |
| `returns_only(f)` | No (independent) | Yes (within declared bounds) | No | — |
| `repeatable(f)` and `nonescaping_args(f)` | Yes | No | No | `returns_only(f)` |

- `nonescaping_args(f)` strictly implies `returns_only(f)`; the converse does NOT hold.
- Neither `nonescaping_args(f)` nor `returns_only(f)` implies `repeatable(f)`.
- For example, a closure returning its passed pointer satisfies `relay`'s `returns_only(f)` requirement, whereas a closure writing that pointer into a captured external slot violates both `nonescaping_args(f)` and `returns_only(f)`.
- Named function callbacks are checked against their declared interface contracts, including all `connect` sources they declare.

#### HO-DOSL `CallSpec` and Polymorphic Forwarding (`'call_outcomes`, `'call_view`)

In HO-DOSL (Higher-Order Dependent Ownership and Separation Logic), `repeatable`, `returns_only`, and `nonescaping_args` (defined in the built-in `verification` package and exported through the default prelude), together with refined callback fields carrying `refines { ... }`, all reduce uniformly to a single callable verification summary:

```text
CallSpec { mode, nonescaping_args, returns_only, req, outcomes, ret_view }
```

Passing a callable into a higher-order parameter checks the sub-contract relation:

```text
actual_spec ⊑ required_spec
```

This verification summary has **zero impact** on runtime ABI and **zero impact** on the Propositional Type Checker (PTC).

Higher-order functions can polymorphically forward a callback's actual memory effects and return reachability in their signatures using the postfix take-view forms **`f(a1, ...)'call_outcomes`** and **`f(a1, ...)'call_view`**:

```flurry
pub fn apply(f: %c fn(T) -> U, value: T) -> &f(value)'call_view U
where T, U, c: Type.vars.Closure,
    outcomes f(value)'call_outcomes
{
    f(value)
}
```

Rules for `'call_outcomes` and `'call_view`:
1. **Type-checked without execution**: Inside the specification context, `f(value)` undergoes complete, normal call type-checking, but performs **no** runtime invocation and does **not** consume affine arguments (`value` remains fully available for the runtime call in the body).
2. **Call-site instantiation**: At each call site, the checker instantiates `apply` with the actual callback's `CallSpec`:
   - A pure callback preserves purity and yields an empty return view.
   - A borrowing or read/write callback propagates its exact memory effects and return dependencies.
   - An opaque callback without a concrete body falls back conservatively to preserve soundness.

#### Component-Wise Sub-Contract Checking (`actual_spec ⊑ required_spec`)

When passing a callable with `actual_spec` into a parameter expecting `required_spec`, each field of `CallSpec` is checked in its sound variance direction:

| `CallSpec` Field | Variance / Ordering Direction | Meaning |
|---|---|---|
| `mode` | Actual mode must satisfy required mode (e.g., repeatable satisfies once) | A repeatable callback may be passed where a single-call callback is expected, never vice versa |
| `nonescaping_args` | `required.nonescaping_args => actual.nonescaping_args` | If the interface forbids argument escape, the callback must prove non-escape |
| `returns_only` | `required.returns_only => (actual.returns_only or actual.nonescaping_args)` | Non-escaping callbacks automatically satisfy `returns_only` |
| `req` (preconditions) | Contravariant: `required.req => actual.req` | Callback MUST NOT demand stronger preconditions than the caller guarantees |
| `outcomes` (effects/ensures) | Covariant: `actual.outcomes ⊆ required.outcomes` | Callback MUST NOT emit undeclared effects or weaken promised postconditions |
| `ret_view` (return reachability) | Covariant: `actual.ret_view ⊆ required.ret_view` | Returned dependencies MUST stay within the declared reachability upper bound |

#### Higher-Order Interface Design Matrix

When designing a higher-order interface, explicitly account for every usage pattern:

| Usage Pattern | Relationship That Must Be Preserved |
|---|---|
| Immediate single call | Call preconditions, result delivery, and post-call environment exit state |
| Invocation inside a loop | Proof that entry conditions re-hold on every iteration (`repeatable(f)`, plus loop invariants) |
| Returning the callback unchanged | Transfer of the full environment and all remaining responsibilities to the caller |
| Composing callbacks into a new callback | New environment owns both callbacks and preserves their combined dependencies and ordering |
| Storing the callback in an outer container | Environment and every transitively reachable dependency satisfy the container's lifetime bounds |

Matching parameter and return types alone never answers "how many times will this callback run?" A one-shot callback that consumes its capture MUST never be passed to an interface requiring repeated invocation on the assumption that later inlining might remove the conflict.

Finally, keep the two verification layers separate: memory effects, access permissions, and post-call program state belong to the **program verification layer**. **PTC** checks type propositions and does not attempt full behavioral proofs of higher-order programs.

## Common Examples

### Environment-Free Target

```flurry
fn apply_plain(action: fn(u32) -> u32, value: u32) -> u32 {
    action(value)
}

fn increment(value: u32) -> u32 {
    value + 1
}

test {
    println("{}", apply_plain(increment, 7));
    println("{}", apply_plain(|value: u32| value + 2, 7));
}
```

**Output:** `8`, then `9`.

Neither `increment` nor the non-capturing lambda requires an outer local environment, so both match `fn(u32) -> u32`.

### Selecting a Function Value at Runtime

```flurry
fn identity(value: u32) -> u32 {
    value
}

fn halve(value: u32) -> u32 {
    value / 2
}

fn transform(value: u32, reduce: bool) -> u32 {
    let action: fn(u32) -> u32 = if reduce {
        halve
    } else {
        identity
    }
    action(value)
}

test {
    println("{} {}", transform(20, false), transform(20, true));
}
```

**Output:** `20 10`.

`reduce` is an ordinary runtime parameter, so selection happens at runtime. Both `halve` and `identity` satisfy the same environment-free interface; the backend may lower `action(value)` to an indirect call or devirtualize it into direct control flow when proven safe.

Attempting to pass a capturing closure to `apply_plain` is rejected:

```flurry
-- Rejected: apply_plain's target type cannot deliver the captured offset.
fn invalid_plain_target(offset: u32) -> u32 {
    let action = |value: u32| value + offset;
    apply_plain(action, 7)
}
```

### Accepting Callbacks with Environments

```flurry
fn apply(action: %c fn(u32) -> u32, value: u32) -> u32
where c: Type.vars.Closure
{
    action(value)
}

test {
    let offset: u32 = 10;
    let first = apply(|value: u32| value + offset, 5);
    let second = apply(|value: u32| value, 5);
    println("{} {}", first, second);
}
```

**Output:** `15 5`.

`apply` accepts both a capturing closure (`c = %{offset: u32}`) and a non-capturing closure (`c = %{}`) without erasing captures into `Any` or boxing them into a shared heap layout.

### Preserving Complete Closure Type Across Forwarding

```flurry
fn relay(action: %c fn(u32) -> u32) -> %c fn(u32) -> u32
where c: Type.vars.Closure
{
    action
}

test {
    let offset: u32 = 3;
    let action = relay(|value: u32| value + offset);
    println("{}", action(4));
}
```

**Output:** `7`.

`relay` transfers the entire closure value and its responsibilities intact without erasing the environment to a plain `fn`.

### Returning an Owned Environment

```flurry
fn make_offset(offset: u32) -> %{offset: u32 = offset} fn(u32) -> u32 {
    |value: u32| value + offset
}

test {
    let action = make_offset(10);
    println("{}", action(5));
}
```

**Output:** `15`.

The returned environment owns a valid `u32` copy and does not depend on `make_offset`'s stack frame remaining alive. The environment binding specification in the return type corresponds directly to the lambda's capture without triggering a duplicate capture.

### Composing Two Callbacks with Complete Environments

```flurry
fn compose(
    first: %a fn(u32) -> u32,
    second: %b fn(u32) -> u32,
) -> %{
    first: %a fn(u32) -> u32 = first,
    second: %b fn(u32) -> u32 = second,
} fn(u32) -> u32
where a: Type.vars.Closure,
    b: Type.vars.Closure
{
    |value: u32| {
        let middle = first(value);
        second(middle)
    }
}

test {
    let limit: u32 = 10;
    let clamp = |value: u32| {
        if value > limit {
            limit
        } else {
            value
        }
    }
    let halve = |value: u32| value / 2;
    let action = compose(clamp, halve);
    println("{} {}", action(8), action(28));
}
```

**Output:** `4 5`.

The composed environment acquires `first` and `second` in order of first lexical occurrence. Each field is itself a full callable value (`first` internally retains `limit`). Once `compose` returns, its parameter slots end, while ownership has moved cleanly into the returned environment.

In this test both `clamp` and `halve` remain repeatable in their current state, so `action` can be called twice. Note that `compose`'s syntax itself does NOT make arbitrary inputs repeatable: if either input consumes a capture on call, the composed closure preserves that post-call state transition.

### Same Environment Type Holding Distinct Runtime Values

Continuing with `make_offset`:

```flurry
test {
    let first = make_offset(10);
    let second = make_offset(20);
    println("{} {}", first(1), second(1));
}
```

**Output:** `11 21`.

Different numeric values inside the environment do NOT create distinct nominal closure types, yet each call MUST run against its own runtime environment—type equivalence never authorizes reusing `first`'s captured `10` when calling `second`.

### Forwarding a Closure Does Not Execute It Eagerly

Continuing with `relay`:

```flurry
test {
    let label: u32 = 7;
    let action = relay(|value: u32| {
        println("callback {}", label);
        value
    });
    println("relayed");
    println("result {}", action(3));
}
```

**Output:** `relayed`, `callback 7`, `result 3`.

`relay` transports the environment and responsibility without invoking the callback body to determine its return type.

### Contract Rejection Examples: `repeatable` and `nonescaping_args`

The following standalone examples illustrate exact contract rejection boundaries:

```flurry
struct Token {
    id: u32,
}

fn spend(token: Token) -> u32 {
    token.id
}

pub fn twice(f: %c fn() -> u32) -> u32
where c: Type.vars.Closure, requires repeatable(f)
{
    f() + f()
}

-- Rejected: closure moves token on its first call, failing `requires repeatable(f)`.
fn invalid_non_repeatable() -> u32 {
    let token = Token { id: 1 }
    twice(|| spend(token))
}
```

```flurry
pub fn inspect(f: %c fn(*u32) -> u32) -> u32
where c: Type.vars.Closure, requires nonescaping_args(f)
{
    var x = 42u32;
    f(x.ref)
}

-- Rejected: closure stashes the argument pointer into an outer slot,
-- violating `requires nonescaping_args(f)`.
fn invalid_escaping_arg() -> u32 {
    var saved: ?*u32 = null;
    let slot = saved.ref;
    inspect(|p: *u32| {
        slot.* = p;
        p.*
    })
}
```

### Polymorphic Effect and View Forwarding with `CallSpec`

```flurry
pub fn apply_poly(f: %c fn(T) -> U, value: T) -> &f(value)'call_view U
where T, U, c: Type.vars.Closure,
    outcomes f(value)'call_outcomes
{
    f(value)
}

test {
    let pure_res = apply_poly(|x: u32| x + 1, 41);
    var counter: u32 = 10;
    let ptr = counter.ref;
    let borrowed = apply_poly(|p: *u32| p, ptr);
    println("{} {}", pure_res, borrowed.*);
}
```

**Output:** `42 10`.

At the first call site, `apply_poly` instantiates with a pure `CallSpec` and an empty return view. At the second call site, `apply_poly` forwards the dependency on `ptr` through `&f(value)'call_view`, allowing the caller to verify that `borrowed` remains valid while `counter` is live.

### Combining `repeatable` and `nonescaping_args` Inside a Loop

When a higher-order function invokes the same callback across multiple iterations while lending a local address on each iteration, BOTH obligations must be declared explicitly:

```flurry
pub fn observe_three_times(f: %c fn(*u32) -> u32) -> u32
where
    c: Type.vars.Closure,
    requires repeatable(f),
    requires nonescaping_args(f),
{
    var total: u32 = 0;
    var step: u32 = 1;
    while step <= 3 {
        let local_copy = step * 10;
        total += f(local_copy.ref);
        step += 1;
    }
    total
}

test {
    let sum = observe_three_times(|p: *u32| p.* + 1);
    println("{}", sum);
}
```

**Output:** `63` (`11 + 21 + 31`).

- `repeatable(f)` proves that `f` remains callable on iterations 2 and 3.
- `nonescaping_args(f)` proves that `local_copy.ref` does not outlive the loop iteration in which `local_copy` is created and destroyed.
- Omitting either requirement causes verification of `observe_three_times` to fail at its own definition boundary.

### Distinguishing `returns_only` from `nonescaping_args`

```flurry
pub fn relay_ptr(p: *i32, f: %c fn(*i32) -> *i32) -> &p &f *i32
where
    c: Type.vars.Closure,
    requires returns_only(f),
{
    f(p)
}

test {
    let number: i32 = 99;
    let out = relay_ptr(number.ref, |q: *i32| q);
    println("{}", out.*);
}
```

**Output:** `99`.

Here `|q: *i32| q` returns `q` along the declared return path without storing it externally, so it satisfies `returns_only(f)` (whereas it would NOT satisfy `nonescaping_args(f)` because `q` escapes via the return value).

### Rejected: Dropping Preconditions When Forming a Function Value

```flurry
fn safe_div(lhs: u32, rhs: u32) -> u32
where requires rhs != 0
{
    lhs / rhs
}

-- Rejected: converting `safe_div` into an unconstrained `fn(u32, u32) -> u32`
-- drops the `rhs != 0` call obligation.
fn invalid_drop_precondition() -> u32 {
    let op: fn(u32, u32) -> u32 = safe_div;
    op(10, 0)
}
```

A function carrying a precondition cannot silently degrade into an unconstrained function value whose callers are not obligated to prove that precondition.

### Storing a Closure in an Outer Scope vs. Escaping Local Pointers

```flurry
fn store_and_call(action: %c fn(u32) -> u32) -> u32
where c: Type.vars.Closure
{
    let saved = action;
    saved(10)
}

test {
    let base: u32 = 5;
    println("{}", store_and_call(|x: u32| x + base));
}
```

**Output:** `15`.

When a closure is moved into a longer-lived variable or container, every dependency in its environment must outlive that destination. A closure capturing a value copy (`base: u32`) can be returned or stored freely; a closure capturing a pointer to an inner block local is rejected at the escape boundary:

```flurry
-- Rejected: the closure captures `local.ref`, which expires when the `do` block exits.
fn invalid_stored_closure() -> u32 {
    let escaped = do {
        let local: u32 = 7;
        let ptr = local.ref;
        |x: u32| x + ptr.*
    };
    store_and_call(escaped)
}
```

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust assigns each closure expression a unique anonymous nominal type and expresses higher-order callability through `Fn`, `FnMut`, and `FnOnce` traits ([Rust closures](https://doc.rust-lang.org/reference/types/closure.html)). Flurry uses environment qualification (`%c fn(...) -> R`) plus explicit verification predicates (`repeatable`, `nonescaping_args`, `returns_only`, `CallSpec`) without minting per-creation-site nominal closure types.
- **C++**: C++ accepts lambdas generically via templates or type-erases them through library wrappers such as `std::function` ([C++ lambda](https://eel.is/c++draft/expr.prim.lambda)). Flurry retains full environment structure in `%c` without type erasure or implicit heap allocation.
- **C and Zig**: C pairs function pointers with untyped `void*` context pointers ([C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)), and Zig combines explicit structs with `comptime` generics ([Zig functions](https://ziglang.org/documentation/master/#Functions)). Carrying a context representation alone does not prove pointee liveness or non-escape; Flurry checks those obligations directly through reachability and `CallSpec`.

## Runtime Implementation Guide

1. **Callable representation**: A closure value can be represented as a code entry paired with a valid environment location, or lowered during specialization to pass environment fields directly as extra arguments.
2. **Direct vs. indirect calls**: When the callee target is statically known, the backend may devirtualize and eliminate indirect dispatch; for dynamically selected function values, dispatch proceeds through the actual runtime interface.
3. **Zero unnecessary copying**: Delivering a closure across function boundaries does NOT mandate copying the entire environment. Moves, shared references, and indirect acquisition must strictly match verified resource contracts; an address pointing to a short-lived stack environment MUST never masquerade as an owned environment.
4. **Returning closures**: When returning a closure, the result slot carrying the environment must remain valid after local stack cleanup runs. External dependencies embedded inside the environment are verified independently—having a valid return slot never proves that internal captured pointers remain valid.
5. **Callback composition**: Composed callbacks may store both sub-environments as fields or use an equivalent direct-passing representation. Either lowering MUST preserve execution order and ownership:
   - Invoke `second` only after `first` successfully delivers its output.
   - If `first` exits via error or abort, do not start `second`.
   - Any environment fields belonging to uninvoked callbacks still run cleanup on exit.

## Compiler Implementation Guide

1. **Decomposed comparison**: Compare body signatures, qualifiers/modifiers, and environment contexts separately, applying empty-environment elimination and valid alpha-renaming of local bindings.
2. **Sub-contract checking**: Preserve callback requirements, effects, return dependencies, and post-call states; verify `actual_spec ⊑ required_spec` at every callback substitution boundary.
3. **Per-call environment instantiation**: Instantiate environment correspondences separately for each concrete call site; never substitute "same type" for "same runtime object."
4. **Control-flow resource tracking**: Analyze storage, invocation, and result propagation inside higher-order bodies by combining resource states along actual control-flow paths.
5. **Representation selection**: Choose physical carrying strategies and calling conventions based on escape analysis and ABI requirements, generating code and environment-delivery instructions last.

### Soundness Boundaries for Generic `c` and Composition

- **Opaque `c: Type.vars.Closure`**: When `c` is unconstrained, retain all environment obligations conservatively. Knowing only that `c` exists never authorizes assuming `Copy`, absence of pointer dependencies, or arbitrary field reordering.
- **User-`impl` eligibility**: Enforce the ban on user `impl`s for closure, CMTT, and reachability types during trait/impl selection so blanket generic `impl`s cannot override language-defined call semantics.
- **Composite state transitions**: Composing higher-order callbacks composes not only function types, but also post-call state transitions. Every exit records which environment fields remain live, which original environment(s) the result depends on, and which external objects must remain valid. When a required higher-order preservation property cannot be derived from the interface alone, require explicit program contracts or checked assumptions—never push verification gaps onto PTC to guess.

### Verification Layer Boundary: PTC vs. Program Verification

| Responsibility | Handled By | Examples |
|---|---|---|
| Structural type equality & alpha-equivalence | PTC ([Propositional Constraints](../type/propositional-constraints/index.md)) | `%{} F ≡ F`, dependent `fn(comptime T: Type, x: T) -> T` identity, normal-form head preservation |
| Callback repeatability & argument non-escape | Program Verification (`fcu_verify` / HO-DOSL) | `requires repeatable(f)`, `requires nonescaping_args(f)`, `requires returns_only(f)` |
| Polymorphic effect & return-view propagation | Program Verification (`CallSpec`) | `f(value)'call_outcomes`, `f(value)'call_view`, `actual_spec ⊑ required_spec` |
| Post-call capture state & escape safety | Program Verification ([Reachability](../resource-management/reachability.md)) | Tracking moved-out fields across branches and validating pointer lifetimes |
