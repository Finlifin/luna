# 15. Generics and where Clauses

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/15-generics-and-where-clauses.md)

Flurry declares generic parameters in `where` clauses on `struct`, `enum`, `trait`, and ordinary `fn` declarations, rather than placing angle-bracket parameter lists on the declaration header. Keeping declaration parameters in `where` leaves `<...>` in declarations dedicated to normal-form type constructors (`pure comptime fn Name<...> -> Type`), while call sites and type applications still apply arguments with `<...>`.

By the end of this chapter, you will know how to write type, value, and optional generic parameters, constrain them with `requires` and `:-`, instantiate them implicitly or explicitly, and predict what the compiler checks at the definition site versus at each call site.

## Generic Parameters in `where` Clauses

A `where` clause can declare four kinds of generic inputs:

- **Type parameters**: `where T` (shorthand for `where T: Type`) or `where T, U`.
- **Compile-time value parameters**: `where N: usize`, `where enabled: bool`, or any other compile-time value domain.
- **Optional clause parameters with defaults**: `where .T: Type = u32` or `where .capacity: usize = 64` (leading dot `.` and `= default` are both mandatory on the declaration).
- **Propositional constraints (`requires`)**: trait bounds (`requires T :- Eq`) and compile-time value predicates (`requires N > 0`).

Here is a fixed-capacity sliding window combining a type parameter, a compile-time value parameter, an optional default, and a `requires` constraint:

```flurry
struct FixedWindow
where
    T,
    .N: usize = 8,
    requires N > 0,
{
    items: Array<T, N>,
    len: usize,
}
```

When writing an `impl` block for a parameterized type, bind the parameters in the `impl`'s own `where` clause and supply them in the target type head. Never repeat `= default` on an `impl` header:

```flurry
impl FixedWindow<T, .N = N>
where
    T,
    N: usize,
    requires N > 0,
{
    pub fn new(initial: T) -> Self
    where
        requires T :- Copy,
    {
        FixedWindow<T, .N = N> {
            items: Array<T, N>.from_repeat(initial),
            len: 0,
        }
    }

    pub fn capacity(*self) -> usize {
        N
    }

    pub fn push(*self, value: T) -> bool {
        return false while self.len.* >= N;
        self.items[self.len.*].* = value;
        self.len.* += 1;
        true
    }
}
```

Notice two syntactic details in `FixedWindow`:

1. `FixedWindow` is declared as `struct FixedWindow where T, ...` — never `struct FixedWindow<T>`.
2. On the `impl`, `N: usize` is an ordinary clause parameter without a leading `.` or `= 8`, while `.N = N` supplies the optional parameter slot of `FixedWindow`.

## Declaring vs. Constraining Parameters

There are two valid ways to introduce a type parameter with trait bounds in a `where` clause:

```flurry
-- Explicit separation: declare `T`, then constrain it in `requires`.
fn are_equal(left: *T, right: *T) -> bool
where
    T,
    requires T :- Eq,
{
    left.eq(right)
}

-- Combined shorthand: declare and constrain `T` in one clause.
fn clone_pair(left: *T, right: *T) -> Tuple<T, T>
where
    T :- Clone + Eq,
{
    (left.*.clone(), right.*.clone())
}
```

`+` combines multiple positive trait requirements (`T :- Clone + Eq`). `requires` never introduces a new parameter name and is not an infix operator between a parameter and a trait:

```flurry
-- Compile-time error: `requires` cannot sit between `T` and `Eq`.
-- fn invalid_bound(left: *T, right: *T) -> bool
-- where T requires Eq
-- {
--     left.eq(right)
-- }
```

Use either `where T :- Eq` or `where T, requires T :- Eq`.

## Implicit and Explicit Instantiation

At call sites, Flurry infers omitted generic parameters from the argument types and expected return type whenever they are uniquely determined. When inference cannot determine a parameter — or when you want to override an optional default — supply arguments explicitly with `<...>`:

```flurry
fn pick_first(a: T, b: T) -> T
where
    T,
{
    a
}

fn scaled_limit(base: usize) -> usize
where
    .factor: usize = 2,
    requires factor > 0,
{
    base * factor
}

test instantiation_forms {
    -- Implicit instantiation: `T` is inferred as `u32`.
    let x = pick_first(10u32, 20u32);

    -- Explicit positional instantiation: fixes `T = i64` for untyped literals.
    let y = pick_first<i64>(10, 20);

    -- Optional clause default (`factor = 2`), explicit override, and empty `<>`.
    let doubled = scaled_limit(16);
    let quadrupled = scaled_limit<.factor = 4>(16);
    let default_explicit = scaled_limit<>(16);

    -- Parameterized struct using default `.N = 8` vs. explicit `.N = 4`.
    var small = FixedWindow<u32, .N = 4>.new(0);
    var standard = FixedWindow<u32>.new(0);
    let _ = small.push(x);
    let _ = standard.push(y.as(u32));
    println("{} {} {}", doubled, quadrupled, default_explicit);
}
```

Optional clause parameters follow strict named-supply rules:

- Omitting `.factor` evaluates the default (`2`) in the declaration's definition scope.
- Overriding `.factor` requires the named form `<.factor = 4>` — positional `<4>` is rejected for an optional parameter.
- Later defaults in the same `where` clause may depend on earlier parameters using explicit `defer` whenever the earlier parameter is not yet concrete (for example, `.double_n: usize = defer (N * 2)`).

## Definition-Site Checking vs. Call-Site Specialization

Generic functions and types in Flurry pass through two distinct compilation phases:

1. **Definition-site checking (`normalization`)**: Every ordinary `fn`, `struct`, `enum`, and `trait` is type-checked once at its definition site under **`ordinary`** rules. Every method call, operator, or field access inside the body must be justified by the parameter types and `where` / `requires` bounds declared on that definition.
2. **Call-site specialization (`instantiation`)**: When a caller supplies concrete type and value arguments (such as `T = u32`, `N = 4`), the compiler substitutes those concrete inputs, verifies any `requires` constraints and deferred checks (such as `assumes`), evaluates remaining compile-time expressions, and emits specialized machine code for that concrete instantiation.

This separation has two immediate practical consequences:

- **Broken generics fail early**: You do not need a test calling every branch of a generic function to catch a missing trait bound or a type mismatch. Even an unused function is checked at its definition site.
- **Zero-overhead specialization**: Once instantiation supplies concrete `T` and `N`, the compiler knows exact layouts and concrete callees, so generic abstractions compile down to direct, unboxed operations without runtime dictionaries.

```flurry
-- Compile-time error at the definition site (even with zero callers):
-- `T` has no bound proving it supports `+`.
-- fn bad_sum(a: T, b: T) -> T
-- where T
-- {
--     a + b
-- }

-- Valid: `Add<.Rhs = T>` justifies `+`, and `Output == T` justifies the return type.
fn sum_same(a: T, b: T) -> T
where
    T :- Add<.Rhs = T>,
    requires T.as(Add<.Rhs = T>).Output == T,
{
    a + b
}
```

Constraint checking on `requires` also runs eagerly at each instantiation site:

```flurry
-- Compile-time error at instantiation: `0 > 0` is false.
-- let invalid = FixedWindow<u32, .N = 0>.new(0);
```

When you write compile-time metaprogramming inside `comptime fn` or `comptime { ... }`, Flurry uses a more permissive **`loose`** checking regime that allows certain constraint checks to wait until concrete compile-time inputs arrive (covered in [21. Compile-Time Computation and Stage Separation](21-compile-time-computation-and-staging.md)). Ordinary runtime functions — even ones nested inside a `comptime fn` — always enforce strict definition-site `ordinary` checking.

## Summary

| Construct | Syntax | Key Rule |
|---|---|---|
| Type parameter | `where T` or `where T: Type` | Declared in `where`, never `struct Foo<T>` or `fn f<T>` |
| Value parameter | `where N: usize` | Compile-time value available in types and expressions |
| Optional clause parameter | `where .N: usize = 8` | Declaration requires `= default`; `impl` omits `= default`; override with `.N = val` |
| Trait bound | `where T :- Eq + Clone` or `where T, requires T :- Eq` | Never write `where T requires Eq` |
| Value constraint | `where N: usize, requires N > 0` | Checked at every instantiation site |
| Definition vs. call site | Normalization (`ordinary`) then instantiation | Missing bounds fail at the definition site even with zero callers |

---

- **Previous:** [14. Practice: Host I/O, Formatting, and HashMap Indexing](14-working-with-host-io-and-files.md)
- **Index:** [Tutorial Index](README.md)
- **Next:** [16. Traits, Implementations, and derive](16-traits-impls-and-derivation.md)
- **Authoritative Docs:** [Normalization and Instantiation](../docs/comptime/normalization-and-instantiation.md) · [Parameters and Default Values](../docs/functions/parameters.md) · [Interface Declarations and Contracts](../docs/traits/declarations.md)
