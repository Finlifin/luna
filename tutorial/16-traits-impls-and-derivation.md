# 16. Traits, Implementations, and derive

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/16-traits-impls-and-derivation.md)

In everyday Flurry code, you interact with traits in three stages of increasing customizability: first you **derive** standard protocols on your data types, then you write manual **`impl Trait for T`** blocks when a type needs custom behavior, and finally you **design your own `trait`** when multiple types need to share an abstract contract.

This chapter walks through that exact workflow, shows how `.as(Trait)` resolves ambiguities and projects associated items, and catalogs the core built-in protocols you will use across `builtin` and `std`.

## Stage 1: Start with `derive`

Most structs and enums need structural equality, copying, cloning, or debug formatting. Rather than writing boilerplate `impl` blocks by hand, attach a standalone `derive` declaration after your type:

```flurry
enum HttpStatus {
    ok,
    not_found,
    internal_error,
}

derive Copy, Clone, Eq, Debug for HttpStatus;
```

A single anonymous `derive` accepts a comma-separated list of traits sharing the same target type and `where` clause, and expands each one into an ordinary `impl` that passes the full type-checking and coherence pipeline. For generic types, put the required element bounds in `where`:

```flurry
struct RangePair
where
    T,
{
    low: T,
    high: T,
}

derive Clone, Copy, Eq for RangePair<T>
where
    T :- Copy + Eq;
```

Two additional `derive` forms cover specialized cases:

- **Explicit strategy selection (`.use(strategy)`)**: A trait may register a default strategy (`^attrs.derivation.default`), or you can pick an explicit strategy with `derive FormatLabel<.json>.use(json_label) for Record;`. If an explicit strategy fails its preconditions, the compiler rejects it immediately rather than falling back silently to a default.
- **`unsafe derive`**: Deriving an `unsafe trait` (such as a custom safety-invariant marker) requires writing `unsafe derive TrustedMarker for Handle;` to explicitly accept the trait's invariant. Writing custom `derive fn` generators with structural reflection is covered in [23. Attributes, Structural Reflection, and Custom derive fn](23-attributes-reflection-and-custom-derivers.md).

## Stage 2: Implement Existing Traits with `impl Trait for T`

When structural field-by-field behavior is not what you want — for example, ignoring a cached field during equality, defining a custom sort order, formatting human-readable output, or adding a custom literal suffix — implement the trait directly with `impl Trait for T`.

Here is a versioned identifier implementing `Eq`, `Ord`, `Hash`, and `Display` against the exact signatures in `library/builtin/`:

```flurry
use builtin.fmt.{ByteWriter, Display}

struct SemVer {
    major: u32,
    minor: u32,
    patch: u32,
}

derive Clone, Copy for SemVer;

impl Eq for SemVer {
    fn eq(*self, other: *Self) -> bool {
        self.major.* == other.major.*
            and self.minor.* == other.minor.*
            and self.patch.* == other.patch.*
    }
}

impl Ord for SemVer {
    fn cmp(*self, other: *Self) -> Order {
        if self.major.* != other.major.* {
            return self.major.cmp(other.major);
        }
        if self.minor.* != other.minor.* {
            return self.minor.cmp(other.minor);
        }
        self.patch.cmp(other.patch)
    }
}

impl Hash for SemVer {
    fn hash(*self, state: *H) -> void
    where
        H: Type,
        requires H :- Hasher,
    {
        state.as(Hasher).write_u32(self.major.*);
        state.as(Hasher).write_u32(self.minor.*);
        state.as(Hasher).write_u32(self.patch.*);
    }
}

impl Display for SemVer {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where
        W :- ByteWriter,
    {
        self.major.fmt(output)!;
        output.write_str(".")!;
        self.minor.fmt(output)!;
        output.write_str(".")!;
        self.patch.fmt(output)
    }
}
```

Notice how `Ord` provides default methods (`lt`, `le`, `gt`, `ge`, `min`, `max`, `clamp`) and `Eq` provides default `ne`, so implementing `eq` and `cmp` unlocks all comparison operators (`==`, `!=`, `<`, `<=`, `>`, `>=`) on `SemVer`.

### Custom Literal Suffixes (`LiteralInto`)

Suffixed literals such as `50ms` desugar to `LiteralInto<suffix, R> for S`, where `suffix` is a `Symbol` (`.ms`) and `R` is the target type:

```flurry
struct Millis {
    value: u64,
}

derive Clone, Copy, Eq for Millis;

impl LiteralInto<.ms, Millis> for Integer {
    pure fn literal_into(comptime value: Integer) -> Millis {
        Millis { value: value.as(u64) }
    }
}

test literal_suffix_example {
    let timeout: Millis = 250ms;
    println("{}", timeout.value);
}
```

Because `R` is part of the complete trait instance `LiteralInto<.ms, R>`, the same suffix `.ms` can legally convert into multiple distinct types when surrounding type context disambiguates `R`.

### Implementing `Iterator`

Flurry's core `Iterator` protocol pairs an associated `Item` type with an inline push method `iterate(self)` that emits items through `builtin.iterator.emit_item`:

```flurry
use builtin.iterator.emit_item;

struct Countdown {
    current: u32,
}

impl Iterator for Countdown {
    assoc Item: Type = u32;

    inline fn iterate(self) -> #emit_item<u32> void {
        var n = self.current;
        while n > 0 {
            emit_item(n)#;
            n -= 1;
        }
    }
}
```

Implementing `Iterator` immediately gives `Countdown` all default adapters and consumers (`foreach`, `map`, `filter`, `fold`, and more). Inline effects such as `emit_item` are covered in depth in [28. Zero-Overhead Effects: Direct Passing and inline effect](28-zero-overhead-effects-direct-passing-and-inline.md).

## Stage 3: Designing Your Own `trait`

A trait declaration defines an exact behavioral contract using four building blocks:

- **Supertraits (`:-`)**: Written **before** `where` (e.g., `trait Report :- Reading + Named`). Every implementer of `Report` must also implement `Reading` and `Named`.
- **Associated items (`assoc`)**: Types (`assoc Element: Type;`) or compile-time values (`assoc capacity: usize = 1;`). Associated items always use `assoc` (never `type`). If an associated type itself needs parameters, declare it as a compile-time function type with `for<S: Type> Type` (there is no `assoc Output<S>: Type` header form).
- **Required vs. default methods**: Required methods end with `;`; default methods provide a `{ ... }` body checked strictly against the trait's own members and supertraits.
- **`unsafe trait`**: Marks an interface with semantic invariants the compiler cannot prove from method signatures alone (such as `std.mem.Allocator`). Implementers must write `unsafe impl`, while individual method safety still depends solely on whether each method is declared `unsafe fn`.

```flurry
trait Reading {
    fn read(*self) -> u32;
}

trait Named {
    fn name(*self) -> str;
}

trait SampleSource :- Reading + Named
where
    .unit: str = "raw",
{
    assoc Element: Type;
    assoc capacity: usize = 1;

    fn sample(*self) -> Element;

    fn report(*self) {
        println("{} ({}): {}", self.as(Named).name(), unit, self.as(Reading).read());
    }
}
```

In every `impl`, method contracts follow behavioral subtyping: an implementation may accept the same or weaker `requires` preconditions, promise the same or stronger `ensures` postconditions, and return a subset of the trait's error (`!E`) or effect (`#Eff`) rows, while preserving exact `unsafe fn` boundaries and any `pure fn` promise.

## Disambiguation and Projection with `.as(Trait)`

Whenever two traits in scope declare identically named methods — or when you need to project an associated item from a specific trait — use postfix `.as(Trait)`:

```flurry
trait Serialize
where
    format: Symbol,
{
    fn serialize(*self) -> str;
}

struct Metric {
    name: str,
}

impl Serialize<.json> for Metric {
    fn serialize(*self) -> str { "{\"name\":\"metric\"}" }
}

impl Serialize<.text> for Metric {
    fn serialize(*self) -> str { "metric" }
}

test trait_disambiguation {
    let m = Metric { name: "cpu" }

    -- Member shorthand applies `.json` to `Serialize`'s open parameter:
    let a = m.serialize<.json>();

    -- Explicit `.as(Trait)` disambiguates when multiple traits share a method name:
    let b = m.as(Serialize<.text>).serialize();

    println("{} {}", a, b);
}
```

Type-level associated items follow the exact same `.as(Trait)` projection form: `Counter.as(SampleSource).Element` names the `Element` type chosen by `impl SampleSource for Counter`.

## Core Language Protocols

| Protocol | Module | Key Associated / Method Members | Connected Syntax or Role |
|---|---|---|---|
| `Eq` | `builtin` | `where .Rhs: Type = Self`, `fn eq(*self, other: *Rhs) -> bool` | `==`, `!=` |
| `Ord` | `builtin` | `Ord :- Eq`, `fn cmp(*self, other: *Self) -> Order` | `<`, `<=`, `>`, `>=`, `min`, `max`, `clamp` |
| `Hash` / `Hasher` | `builtin` | `fn hash(*self, state: *H) where H: Type, requires H :- Hasher` | Streaming hashing for `HashMap` / `HashSet` |
| `Display` | `builtin.fmt` | `fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void where W :- ByteWriter` | Human-facing formatting via `ByteWriter` |
| `Debug` | `builtin.fmt` | `fn write_debug(*self, output: *W) -> !W.Err void where W :- ByteWriter` | Developer-facing debug formatting via `ByteWriter` |
| `LiteralInto` | `builtin` | `where suffix: Symbol, R: Type`, `pure fn literal_into(comptime value: Self) -> R` | Custom literal suffixes (`50ms`, `32px`) |
| `Iterator` | `builtin` | `assoc Item: Type`, `inline fn iterate(self) -> #emit_item<Item> void` | Push iteration, adapters, and consumers |
| `From` / `Into` / `TryFrom` / `TryInto` | `builtin` | `fn from(source: Source) -> &source Self`, `assoc Err: Type` | Explicit infallible and fallible conversions |
| `Add`, `Sub`, `Mul`, `Div`, `Rem` | `builtin` | `where .Rhs: Type = Self, .postfix: str = ""`, `assoc Output: Type` | Arithmetic and postfix operators (`+`, `++`, `+%`, `+\|`, `+.`) |

---

- **Previous:** [15. Generics and where Clauses](15-generics-and-where-clauses.md)
- **Index:** [Tutorial Index](README.md)
- **Next:** [17. Partial Specialization, Structural Specificity, and Coherence](17-specialization-and-coherence.md)
- **Authoritative Docs:** [Interface Declarations and Contracts](../docs/traits/declarations.md) · [Derivation and Strategies](../docs/traits/derivation.md) · [Syntax Protocols](../docs/traits/protocols.md) · [Fundamental Builtin Traits](../library/builtin/protocols/traits.fl)
