# 18. Closures, Higher-Order Functions, and dyn Trait

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/18-closures-higher-order-functions-and-dyn.md)

Higher-order APIs need to accept callbacks without forcing hidden heap allocations, and polymorphic collections sometimes need to store values of different concrete types behind a single runtime interface. Flurry handles both without hiding ownership or memory costs: closures carry explicit environment types (`%c fn(...)`), and dynamic dispatch is always opt-in through `dyn Trait` and `.dyn(Trait)`.

## Lambdas and Capture Semantics

A lambda expression constructs an anonymous callable value directly in an expression. Single-expression bodies follow the parameter list directly; multi-statement bodies use `{ ... }` (or `do { ... }` when omitting an explicit `-> T` return annotation):

```flurry
test lambda_forms {
    let add_one = |x: u32| x + 1;
    let zero_arg = || 42u32;
    let clamp_step = |x: u32, limit: u32| -> u32 {
        let next = x + 1;
        if next > limit { limit } else { next }
    };
    let _ = (add_one(1), zero_arg(), clamp_step(4, 3));
}
```

Lambda parameters are **anchored only** (`x` or `x: T`); lambdas cannot declare optional `.name = default`, variadic `...xs`, `implicit`, or `comptime` parameters. When the expected signature is known from context, bare identifiers like `|x| x + 1` omit the type annotation (they are never treated as type parameters).

### Value Capture vs. Explicit Pointer Capture

Flurry draws a crisp boundary at closure creation time:

- **`Copy` values** are copied into the closure environment as a snapshot when the lambda is created. Later writes to the outer variable do not change the captured copy.
- **Non-`Copy` values** are **moved** into the environment immediately at creation time, even if the closure is never invoked. Flurry never calls `Clone` implicitly on capture; if you want a duplicate, call `.clone()` explicitly beforehand.
- **Live observation or mutation** is always explicit: capture a pointer obtained with `.ref`. The closure records a reachability dependency on the pointed-to object and cannot escape past that object's lifetime.

```flurry
test capture_value_vs_pointer {
    var count: u32 = 10;
    let snapshot = |delta: u32| count + delta;

    let ptr = count.ref;
    let live_add = |delta: u32| do {
        ptr.* = ptr.* + delta;
        ptr.*
    }

    count = 20;
    println("snapshot={}", snapshot(5)); -- 15 (captured 10)
    println("live={}", live_add(5));     -- 25 (mutated 20 -> 25)
    println("count={}", count);          -- 25
}
```

### Minimal-Place Capture and Cleanup Order

When a lambda accesses fields of an outer struct that does not implement custom whole-struct `Drop`, Flurry captures the **minimal independently deliverable place**: moving `pair.left` into a closure leaves `pair.right` usable in the outer scope (while forbidding a whole-struct move of `pair`). If the struct implements `Drop`, splitting out a non-`Copy` field is rejected because `Drop.drop(*self)` requires a complete object.

Cleanup of a closure environment follows three deterministic rules:

1. Deduplicated captures are ordered semantically by their **first lexical occurrence** in the lambda body.
2. When the closure leaves scope, every remaining live capture is dropped in **reverse** semantic order — even if the closure was never called.
3. Any capture already moved out during an invocation is marked moved-out and skipped at teardown (never double-dropped).

```flurry
struct Trace {
    id: u32,

    fn inspect(*self) -> u32 {
        self.id.*
    }
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn consume(t: Trace) -> u32 {
    t.id
}

test closure_cleanup_order {
    let first = Trace { id: 1 }
    let second = Trace { id: 2 }

    -- Lexical first-occurrence order: `first`, then `second`.
    let action = || do {
        let out = consume(first); -- moves and drops `first` during the call
        out + second.inspect()
    }

    let total = action();
    println("total={}", total);
    -- Scope exit drops only `second` (`first` was already consumed).
}
```

Calling `action()` a second time is rejected at compile time because `first` is moved-out in the post-call environment state.

## Explicit Closure Environments (`%c fn(...)`) and Higher-Order Functions

Every closure has an explicit environment-qualified function type:

| Type Form | Meaning | Accepts |
|---|---|---|
| `fn(P) -> R` | Environment-free callable (`%{} fn(P) -> R`) | Top-level functions and non-capturing lambdas only |
| `%{a: u32} fn(P) -> R` | Concrete closure environment | Lambdas capturing equivalent environment structure |
| `%c fn(P) -> R` (`where c: Type.vars.Closure`) | Environment-parametric callable | Both capturing and non-capturing callables with zero heap allocation |

A capturing lambda never converts silently into a plain `fn(P) -> R`; Flurry does not secretly allocate a heap box to hide captures. Instead, higher-order APIs parameterize over the environment `c: Type.vars.Closure`.

### Callback Contracts and Forwarding Effects

Across a public function boundary, parameter types alone do not say whether a callback can be called multiple times, whether it can stash argument pointers, or what memory effects it performs. Flurry expresses those contracts explicitly:

- `requires repeatable(f)`: every normal and error exit of `f` leaves its captures intact for another call.
- `requires nonescaping_args(f)`: `f` does not retain argument dependencies in its return value, error, capture environment, or external storage — allowing the caller to safely lend pointers to local variables.
- `requires returns_only(f)`: argument dependencies may exit only along `f`'s declared return path, never into `f`'s environment or external memory (`nonescaping_args(f)` implies `returns_only(f)`).
- `f(value)'call_outcomes` and `&f(value)'call_view`: polymorphically forward the actual callback's memory effects and return reachability without executing `f` at specification time.

```flurry
pub fn apply(f: %c fn(T) -> U, value: T) -> &f(value)'call_view U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes f(value)'call_outcomes,
{
    f(value)
}

pub fn run_twice_on_local(seed: u32, f: %c fn(*u32) -> u32) -> u32
where
    c: Type.vars.Closure,
    requires repeatable(f),
    requires nonescaping_args(f),
{
    var local = seed;
    let first = f(local.ref);
    let second = f(local.ref);
    first + second
}
```

When a pure callback is passed to `apply`, `apply` stays pure; when a mutating callback is passed, `apply` forwards its exact memory effects.

Note that closure types belong to the language's embedded layer and cannot serve as the subject of user `impl` blocks (even through a `typealias`). If you want to implement a trait on a closure, wrap it in a nominal `struct`.

## Explicit Type Erasure: `dyn Trait` and `.dyn(Trait)`

Static generics specialize each concrete type at compile time. When you need runtime polymorphism — heterogeneous lists, plugin registries, or runtime-chosen handlers — erase the concrete type explicitly with `.dyn(Trait)` and accept a `dyn Trait` interface:

```flurry
trait Reading {
    fn read(*self) -> u32;
}

struct Gauge {
    value: u32,
}

struct FixedReading {}

impl Reading for Gauge {
    fn read(*self) -> u32 { self.value.* }
}

impl Reading for FixedReading {
    fn read(*self) -> u32 { 100 }
}

fn show_dynamic(reading: *dyn Reading) {
    println("reading={}", reading.read());
}

test dynamic_views {
    let gauge = Gauge { value: 27 }
    let fixed = FixedReading {}
    show_dynamic(gauge.ref.dyn(Reading));
    show_dynamic(fixed.ref.dyn(Reading));
}
```

### Representation, Environments, and Ownership

Dynamic interfaces come in three primary forms:

| Form | Physical Size | `Copy`? | Runs Target `Drop`? | Role |
|---|---|---|---|---|
| `*dyn Trait` | `2 * usize` (data ptr + dispatch ptr) | Yes | No | Borrowed view with empty impl environment |
| `%c *dyn Trait` | `%c` carrier + `2 * usize` view | Depends on `%c` | No | Borrowed view whose selected `impl` needs runtime context |
| `Box<dyn Trait, .A = A, .allocator = alloc>` | Owning handle + dispatch metadata | No (`Once`) | Yes (via dispatch table, frees to `alloc`) | Owned type-erased value crossing scopes |

Type erasure never weakens reachability checking: returning `local.ref.dyn(Reading)` from a function where `local` is stack-allocated is rejected at compile time because the borrowed view still depends on `local`. Likewise, forwarding an environment-carrying dynamic view preserves `%c`:

```flurry
fn relay_reading(reading: %c *dyn Reading) -> %c *dyn Reading
where
    c: Type.vars.Closure,
{
    reading
}
```

### Dynamic Compatibility Rules

Not every trait member can be dispatched through a runtime vtable:

- **Allowed**: ordinary concrete runtime methods, and methods returning `Self` (the result is re-encapsulated into `dyn Trait` using layout and cleanup metadata from the dispatch table, placed into caller-supplied storage such as an explicit-allocator container or a scoped local result slot — never an implicit global heap allocation).
- **Rejected through `dyn Trait`**: comptime-only methods (`^attrs.comptime_phase` / `comptime fn`), methods with open generic clause parameters (`fn echo(*self, x: U) -> U where U`), unsealed abstract associated types, and methods taking a second `*Self` parameter without proof that both `dyn` values hide the same concrete type.

## Summary

- Lambdas use `|x| expr` or `|x| do { ... }`, take anchored parameters only, capture by value at creation time, and observe mutations through explicit `.ref` pointers.
- Closure environments are cleaned up in reverse lexical first-occurrence order, skipping captures already moved out during invocation.
- Use `fn(P) -> R` for non-capturing callables and `%c fn(P) -> R where c: Type.vars.Closure` for general callbacks, paired with `repeatable(f)`, `nonescaping_args(f)`, `returns_only(f)`, `'call_outcomes`, and `'call_view`.
- Use `.dyn(Trait)` for explicit runtime erasure: `*dyn Trait` is a `2 * usize` `Copy` borrowed view, `%c *dyn Trait` carries non-empty implementation environments, and `Box<dyn Trait, ...>` provides owned dynamic storage.

---

- **Previous:** [17. Partial Specialization, Structural Specificity, and Coherence](17-specialization-and-coherence.md)
- **Index:** [Tutorial Index](README.md)
- **Next:** [19. Runtime-Dependent Types and the Allocator Pattern](19-runtime-dependent-types-and-allocators.md)
- **Authoritative Docs:** [Lambdas and Captures](../docs/functions/lambdas.md) · [Closure Environments, Invocation, and Cleanup](../docs/functions/closure-environments.md) · [Function Values and Higher-Order Interfaces](../docs/functions/higher-order-functions.md) · [Dynamic Interfaces and Environments](../docs/traits/dynamic-interfaces.md)
