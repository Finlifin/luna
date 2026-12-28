# 06. Functions, Methods, and Parameter Protocols

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/06-functions-methods-and-parameters.md)

Flurry functions combine predictable left-to-right call evaluation with expressive parameter protocols: inherent methods with `self` / `*self` receivers, automatic receiver adaptation, optional named parameters (`.name = default`), extended property calls (`f { k: v }`), and typed variadics (`...args`).

In this chapter you will learn how function signatures, call evaluation order, method receivers, and parameter categories work in everyday code.

## Functions and Deterministic Evaluation Order

Functions declare explicit parameter types and return types (omitting `-> R` returns `void`). Short single-expression functions may use an expression body `= expr;` instead of a block `{ ... }`:

```flurry
fn decode_u16_be(high: u8, low: u8) -> u16 =
    (high.as(u16) << 8u32) + low.as(u16);

fn clamp_u32(value: u32, lo: u32, hi: u32) -> u32 {
    return lo while value < lo;
    return hi while value > hi;
    value
}
```

Every runtime call evaluates in a fixed, deterministic order:

1. **Callee / receiver** evaluates first.
2. **Explicit arguments** evaluate once each in **left-to-right source order**—even when named arguments appear out of parameter declaration order, and even if a parameter is unused in the callee body.
3. **Omitted optional defaults** evaluate in **parameter declaration dependency order** after all explicit arguments finish.

```flurry
use std.prelude.*;

fn trace(val: u32) -> u32 {
    println("eval {}", val);
    val
}

fn show(.left: u32 = 0u32, .right: u32 = 0u32) {
    println("left={} right={}", left, right);
}

test call_eval_order {
    -- Prints: "eval 2", then "eval 1", then "left=1 right=2"
    show(.right = trace(2u32), .left = trace(1u32));
}
```

If any argument exits early via `?`, `!`, or `return`, later arguments and the callee body never execute, and any already-acquired resources from earlier arguments are dropped cleanly.

## Inherent `impl` Blocks and Receivers (`self` vs. `*self`)

Methods belong in an inherent `impl` block (or inside a `struct` body) and declare either a by-value receiver `self` or a pointer receiver `*self` as their first parameter. Methods without a receiver are associated functions called on the type (`Counter.new(0u32)`).

```flurry
struct Counter {
    value: u32,
    step: u32 = 1u32,
}

impl Counter {
    pub fn new(start: u32) -> Self {
        Counter { value: start }
    }

    -- Pointer receiver `*self`: reads or mutates in place without moving
    pub fn increment(*self) {
        self.value.* += self.step.*;
    }

    pub fn current(*self) -> u32 {
        -- Target-guided Copy read: `self.value` is `*u32`, target is `u32` (Copy)
        self.value
    }

    -- Value receiver `self`: consumes an affine value (or copies a Copy value)
    pub fn into_value(self) -> u32 {
        self.value
    }
}

-- Compile-time error: invalid receiver spellings
-- fn bad1(self.ref) {}       -- write `*self`
-- fn bad2(self: *Self) {}    -- write `*self`
```

Pay close attention to field access through `*self`:

- Because `self` has type `*Counter`, **`self.value` already has type `*u32`** (never write `self.value.ref`).
- Write `self.value.*` to dereference explicitly when mutating (`self.value.* += 1u32`) or when no concrete `Copy` target type is present (`let p = self.value;` keeps type `*u32`).
- When an explicit `Copy` target type *is* present (such as `let n: u32 = self.value;` or returning `self.value` from `-> u32`), Flurry inserts a target-guided pointer read automatically. Target-guided reads **never** move a non-`Copy` field out from behind a pointer.

## Receiver Adaptation

When calling `receiver.method(...)`, you rarely need manual `.ref` or `.*` ceremony. Flurry adapts the receiver through a deterministic sequence:

1. Start from the receiver's current form (searching any explicit `.as(View)` views outermost-first).
2. Follow built-in pointer dereferences (`.*`) and unique `Deref` paths shallowest-first.
3. Once the method is uniquely selected, if it expects `*self`, insert a single terminal `.ref` automatically (or reuse an existing `*Self` pointer directly without copying).

```flurry
fn demo_receiver_adaptation() -> u32 {
    let counter = Counter.new(10u32);
    counter.increment();                -- auto-takes `counter.ref` for `*self`

    let ptr: *Counter = counter.ref;
    let ptr2: **Counter = ptr.ref;
    ptr2.increment();                   -- auto-derefs `**Counter` -> `*Counter`

    counter.into_value()                -- returns 12
}
```

Key boundaries of receiver adaptation:

- The receiver expression is always evaluated **once**.
- Acquiring `*self` for a method call does **not** freeze the receiver while later arguments evaluate; memory contracts verify the post-argument state when the method enters.
- Two competing traits with the same method name are **never** disambiguated by receiver depth (`self` vs. `*self`); disambiguate explicitly with `x.as(TraitName).method()`.

## Optional Named Parameters (`.name = default`)

Optional parameters begin with a leading dot `.` and **must** provide a default expression on the declaration. Callers either omit the parameter (running the default) or override it explicitly by name with `.name = expr`:

```flurry
fn connect(
    host: str,
    .port: u16 = 443u16,
    .retries: u32 = 3u32,
    .timeout_ms: u32 = retries * 1000u32,
) -> Tuple<str, u16, u32> {
    (host, port, timeout_ms)
}

fn demo_optionals() {
    let a = connect("example.com");                         -- port=443, retries=3, timeout=3000
    let b = connect("example.com", .retries = 5u32);        -- timeout=5000 (sees overridden retries)
    let c = connect("example.com", .port = 8443u16, .timeout_ms = 500u32);
    let _ = (a, b, c);
}
```

Four rules govern optional parameters and defaults:

1. **Anchored parameters stay positional.** You cannot pass an ordinary parameter `host` as `.host = "..."`. Conversely, an optional `.port` parameter cannot be passed positionally without `.port = ...`.
2. **Defaults resolve in the function's definition scope** and may reference **earlier** parameters in the same signature (never themselves or later parameters).
3. **Defaults run only when omitted** and execute freshly per call.
4. **Runtime defaults must pass P3 stability and finiteness checking:** they may read prior parameters and stable memory without mutating external state, performing I/O, or looping without a termination proof. Explicit caller overrides (`.timeout_ms = compute_with_io()`) have no P3 restriction.

```flurry
-- Compile-time errors:
-- connect(.host = "example.com");                    -- `host` is anchored, not optional
-- connect("example.com", .port = 80u16, .port = 443u16); -- duplicate named argument
-- connect("example.com", .unknown = 1u32);           -- unknown parameter name
-- let f = |x: u32, .y: u32 = 1u32| x + y;            -- lambdas accept anchored params only
```

## Variadic Parameters and Extended Calls (`f { k: v }`)

Flurry supports two variadic parameter forms using `...name: T`:

- **Positional variadics (`...items: T`):** Collect zero or more positional arguments into a single typed aggregate (a `Tuple` by default, or any type implementing `VariadicCollector`).
- **Extended property variadics (`...props: T`):** Collect `key: value` properties from an extended brace call `callee { k: v, ... }` into an anonymous record (or a custom `ExtendedVariadicCollector`).

Both forms also accept **direct whole-pack supply** via `.name = value` (bypassing element-by-element collection without adding an extra wrapper) and positional **spread** via `...tuple_expr`:

```flurry
fn sum_pair(...items: Tuple<u32, u32>) -> u32 {
    let (a, b) = items;
    a + b
}

fn accept_config(...cfg: T) -> T
where T
{
    cfg
}

fn demo_variadics() -> u32 {
    let s1 = sum_pair(10u32, 20u32);              -- positional collection
    let pair = (10u32, 20u32);
    let s2 = sum_pair(...pair);                   -- tuple spread into positional slots
    let s3 = sum_pair(.items = pair);             -- direct whole-pack supply (no re-wrap)

    -- Extended brace call collects `key: value` properties
    let cfg = accept_config { retries: 3u32, dry_run: false }
    let cfg_copy = accept_config(.cfg = cfg);     -- direct whole-record supply
    s1 + s2 + s3 + cfg_copy.retries
}
```

Keep the four call-site markers distinct:

| Call-Site Syntax | Meaning |
|---|---|
| `expr` | Positional argument (binds next anchored param or feeds positional variadic) |
| `.name = expr` | Direct named supply for an `optional`, `implicit`, or whole `...variadic` slot |
| `key: expr` inside `{ ... }` | Property entry collected by an extended variadic parameter (or `struct` literal field) |
| `...expr` | Spreads a tuple into positional inputs |

Mixing whole-pack `.items = ...` with additional positional inputs for the same variadic slot is a compile-time error.

## Key Takeaways

- Calls evaluate callee/receiver first, then explicit arguments left-to-right in source order, then omitted defaults in declaration dependency order.
- Inherent methods use `self` (by value) or `*self` (by pointer); on `*self`, `self.field` is already `*FieldType`, with automatic target-guided reads for `Copy` targets.
- Receiver adaptation automatically dereferences pointers and inserts a terminal `.ref` for `*self` while evaluating the receiver once.
- Optional parameters use `.name: T = default` on declarations and `.name = val` at call sites; runtime defaults must be P3-stable and finite.
- Positional variadics (`...items`), spreads (`...tuple`), direct pack supply (`.items = pack`), and extended property calls (`f { k: v }`) share one unified parameter protocol; lambdas accept anchored parameters only.

---

**Previous:** [05. Arrays, Slices, Vectors, and Text](05-slices-arrays-vectors-and-strings.md) · **Index:** [Tutorial Home](README.md) · **Next:** [07. Modules, Visibility, Built-in Packages, and Tests](07-modules-packages-and-tests.md)

**Authoritative References:** [Definitions, Calls, and Returns](../docs/functions/calls-and-returns.md) · [Parameters and Default Values](../docs/functions/parameters.md) · [Receiver Adaptation](../docs/type/receiver-adaptation.md)
