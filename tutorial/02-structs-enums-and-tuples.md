# 02. Structs, Enums, Tuples, and Type Aliases

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/02-structs-enums-and-tuples.md)

Everyday data modeling in Flurry relies on four complementary building blocks: `struct` for named records, `enum` for closed tagged variants, `Tuple` for lightweight positional grouping, and `typealias` / `newtype` for naming and separating types. Every `struct`, `enum`, and `newtype` creates a distinct nominal type identity, while `typealias` is completely transparent.

In this chapter you will learn how each type is declared, constructed, and destructured, and which ordering and encapsulation rules the compiler enforces statically.

## Structs

A `struct` declares a fixed set of named fields separated by commas. Fields may carry default initializers (`field: T = expr`).

```flurry
struct Endpoint {
    host: str,
    port: u16 = 8080u16,
    use_tls: bool = true,
}

fn default_endpoint() -> Endpoint {
    -- Supply only required fields; defaults fill `port` and `use_tls`
    Endpoint { host: "api.example.com" }
}

fn custom_endpoint() -> Endpoint {
    -- Explicit properties may appear in any order
    Endpoint {
        use_tls: false,
        port: 9000u16,
        host: "localhost",
    }
}
```

### Construction Rules: Named Fields and Declaration-Order Evaluation

Flurry enforces three strict rules on every `struct` construction:

1. **Always write `field: expr`.** Positional construction and field-name punning (`Endpoint { host, port }`) are not part of Flurry syntax—always write `Endpoint { host: host, port: port }`.
2. **Every field needs a unique source.** Missing a required field (one without a default), repeating a field name, or naming an unknown field is a compile-time error. Flurry never silently zero-fills omitted fields.
3. **Evaluation follows field declaration order, not call-site order.** Even when `custom_endpoint` writes `use_tls` before `host`, the compiler evaluates field expressions in the order declared in `struct Endpoint` (`host`, then `port`, then `use_tls`). When an explicit argument overrides a declared default, the default expression is **not** evaluated at all; when a default is used, it runs freshly for each construction.

```flurry
use std.prelude.*;

fn supply_host() -> str {
    println("1: host");
    "localhost"
}

fn default_port() -> u16 {
    println("2: default port");
    8080u16
}

fn supply_tls() -> bool {
    println("3: tls");
    false
}

struct ServerConfig {
    host: str,
    port: u16 = default_port(),
    use_tls: bool = true,
}

test struct_eval_order {
    -- Prints "1: host", then "2: default port", then "3: tls"
    let cfg = ServerConfig {
        use_tls: supply_tls(),
        host: supply_host(),
    }
    let _ = cfg;
}

-- Compile-time errors:
-- let missing = ServerConfig {}                              -- missing `host`
-- let dup = ServerConfig { host: "a", host: "b" }           -- duplicate `host`
-- let unknown = ServerConfig { host: "a", timeout: 10u32 }  -- unknown field
```

### Evaluation Order vs. Physical Memory Layout

Declaration order governs **initialization order**, not memory layout. For an ordinary `struct`, the compiler is free to reorder physical fields and insert alignment padding for cache and ABI efficiency. When wire formats or hardware layouts require exact declaration-order storage without padding, opt in explicitly with `^attrs.packed.byte` (byte-packed, `align = 1`) or `^attrs.packed.bit` (bit-packed via `BitVec`, covered in Chapter 12).

## Enums and Variant Groups

An `enum` defines a closed nominal set of variants. Ordinary enum variants use `snake_case` (in deliberate contrast to error enum variants, which use `PascalCase`—see Chapter 04). Each leaf variant may be a unit variant, a positional tuple variant, or a named struct variant:

```flurry
enum Command {
    quit,
    sleep(u32),
    resize { width: u32, height: u32 = 480u32 },
}

fn run_command(cmd: Command) -> u32 {
    cmd match {
        .quit => 0u32,
        .sleep(ms) => ms,
        .resize { width: w, height: h } => w * h,
    }
}
```

When the surrounding context already establishes the target `enum` type—such as a function parameter, return type, or type annotation—you may write the concise dot-prefixed shorthand (`.quit`, `.sleep(50u32)`). Outside an enum target context, `.quit` resolves as an independent `Symbol` literal rather than an enum variant.

```flurry
fn demo_enum_shorthand() -> u32 {
    let a = run_command(Command.quit);
    let b = run_command(.sleep(25u32)); -- target type `Command` known from param
    let c = run_command(.resize { width: 640u32 }); -- uses default height 480
    a + b + c
}
```

### Grouped Variants (`group.{ ... }`)

Related variants can be organized hierarchically using variant groups `name.{ ... }`. A group does not create a new type, but matching the group name covers every descendant leaf variant at once:

```flurry
enum Event {
    network.{
        connected,
        received(u32),
        disconnected,
    },
    timer_tick,
}

fn is_network_event(ev: Event) -> bool {
    ev match {
        .network => true,        -- covers connected, received(_), disconnected
        .timer_tick => false,
    }
}

fn inspect_event(ev: Event) -> str {
    -- `'tag_name` yields the declared leaf path ("network.connected", "timer_tick")
    ev'tag_name
}

-- Compile-time errors: a group is neither a value nor an independent type
-- let bad_val = Event.network;
-- fn bad_param(e: Event.network) {}
```

Notice `'tag_name`: on any enum value it returns the declared leaf path as a `str` without moving the enum's payload.

## Tuples and Destructuring

A tuple groups a fixed sequence of heterogeneous values positionally. Tuple types are written `Tuple<T1, T2, ...>`, tuple values are written `(v1, v2, ...)`, and a single-element tuple uses a trailing comma `(v1,)`.

```flurry
fn split_bounds(low: u32, high: u32) -> Tuple<u32, u32> {
    if low <= high {
        (low, high)
    } else {
        (high, low)
    }
}

fn tuple_usage() -> u32 {
    let bounds = split_bounds(20u32, 8u32);
    -- Destructure with `let`
    let (min_val, max_val) = bounds;
    -- Access by compile-time index on Copy elements via `.get(idx)`
    let first = bounds.get(0usize);
    let single: Tuple<u32> = (first,);
    let (only,) = single;
    (max_val - min_val) + only
}
```

You can also destructure structs directly in `let` / `var` bindings (inside patterns, `{ host }` is shorthand for `{ host: host }`):

```flurry
fn extract_endpoint(ep: Endpoint) -> Tuple<str, u16> {
    let { host, port, use_tls: _ } = ep;
    (host, port)
}
```

## `typealias` vs. `newtype`

When giving a domain name to an existing type, Flurry separates transparent aliasing from nominal type safety:

| Construct | Type Identity | Physical Layout | Inherits Methods & Traits? | Conversion |
|---|---|---|---|---|
| `typealias A = T;` | Same type (`A == T`) | Identical to `T` | Yes (it *is* `T`) | None needed |
| `newtype N = T;` | Distinct (`N != T`) | Identical to `T` | **No** | Explicit `.as(N)` / `.as(T)` |

Use `typealias` for readability when values should remain freely interchangeable; use `newtype` when values share a representation (such as `UserId` and `OrderId`, both stored as `u64`) but must never be mixed up.

```flurry
typealias ByteCount = usize;
newtype UserId = u64;
newtype OrderId = u64;

fn load_user(id: UserId) -> u64 {
    id.as(u64)
}

fn id_demo() -> u64 {
    let raw: ByteCount = 42usize;     -- interchangeable with usize
    let uid = raw.as(u64).as(UserId);
    let oid = 99u64.as(OrderId);
    let _ = oid;

    -- Compile-time error: OrderId and UserId are distinct nominal types
    -- load_user(oid);
    -- Compile-time error: u64 does not implicitly convert to UserId
    -- load_user(42u64);

    load_user(uid)
}
```

### Representation Visibility on `newtype`

By default, `newtype Name = Underlying;` keeps the `.as(Name)` / `.as(Underlying)` conversion **private to the defining module and its submodules**. This lets a module enforce validation invariants through public constructors:

```flurry
pub newtype Port = u16;

pub fn make_port(raw: u16) -> ?Port {
    return null while raw == 0u16;
    raw.as(Port)
}

pub fn port_value(port: Port) -> u16 {
    port.as(u16)
}

-- Opt in to cross-module transparent `.as(...)` conversion with `= pub Underlying`:
pub newtype Milliseconds = pub u64;
```

Even with `= pub u64`, `Milliseconds` remains a distinct nominal type from `u64` and does not automatically inherit `u64`'s arithmetic methods or traits. Any methods or traits you want on a `newtype` are declared or derived explicitly on the `newtype` itself.

## Key Takeaways

- `struct` literals require explicit `field: expr` properties, forbid missing/duplicate/unknown fields, evaluate in **field declaration order**, and leave physical memory layout to the compiler unless `^attrs.packed.*` is specified.
- Ordinary `enum` variants use `snake_case`, support unit/tuple/struct payloads and hierarchical `group.{ ... }` matching, and accept `.variant` shorthand whenever the expected enum type is known.
- `Tuple<T1, T2, ...>` groups positional values and destructures cleanly in `let (a, b) = pair;`.
- `typealias` is transparent (`A == T`); `newtype` creates a zero-cost distinct nominal type with module-private `.as(...)` representation conversion by default (or cross-module via `= pub T`).

---

**Previous:** [01. Values, Bindings, and Expressions](01-values-bindings-and-expressions.md) · **Index:** [Tutorial Home](README.md) · **Next:** [03. Control Flow, Pattern Matching, and Jump Guards](03-control-flow-and-pattern-matching.md)

**Authoritative References:** [Structs](../docs/type/user-defined-types/structs.md) · [Enums](../docs/type/user-defined-types/enums.md) · [Newtype and Typealias](../docs/type/user-defined-types/newtype-and-typealias.md) · [Pattern Matching](../docs/control-flow/pattern-matching/index.md)
