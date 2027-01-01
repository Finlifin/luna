# 24. Two-Phase Traits, Comptime Protocols, and Custom Views

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/24-two-phase-traits-and-comptime-protocols.md)

Many types—such as `str`, `?T`, `!E T`, integers, and custom domain structs—live in both `runtime` and `comptime` code. Yet the two stages have different operational rules: runtime methods take `*self` pointers and may use runtime memory or effects, whereas compile-time methods are pointer-free and take value-reference `self`.

Flurry handles cross-stage traits through **ordinary `trait`s** (`impl` / `derive`) paired with **independent `comptime trait`s** (`comptime impl` / `comptime derive`, such as `Eq` / `ComptimeEq` and `ConcatPatternView` / `ComptimeConcatPatternView`), alongside custom `case` pattern views and staged variadic/property collection protocols.

## Trait Form vs. Function Execution Stage

Flurry keeps two properties strictly separate:

1. **Trait declaration form (`trait` vs. `comptime trait`):** Determines whether implementations use `impl` / `derive` or `comptime impl` / `comptime derive`, and which lookup world applies first in runtime vs. comptime expressions.
2. **Function execution stage (`fn` vs. `comptime fn`):** Determines whether a method's body executes at runtime or at compile time.

| Trait Declaration | Lookup World | Fulfilled By |
|---|---|---|
| `trait Tr` | Runtime first (and comptime fallback) | `impl Tr for T` / `derive Tr for T` |
| `comptime trait CTr` | Comptime only (Priority Tier 1 in comptime) | `comptime impl CTr for T` / `comptime derive CTr for T` |

Inside a `comptime impl`, every compile-time method **must explicitly declare `comptime fn` or `pure comptime fn`** and use pointer-free `self` (not `*self`). Neither `comptime trait` nor `comptime impl` silently rewrites an ordinary `fn` into `comptime fn`.

## Pairing a Runtime `trait` with an Independent `comptime trait`

Each trait has one definition identity and one implementation world. When a type participates in both runtime and compile-time code, define an ordinary `trait` for runtime operations (`*self`) and an independent `comptime trait` for compile-time operations (pointer-free `self`):

```flurry
trait CodecInfo {
    fn wire_width(*self) -> usize;
}

comptime trait ComptimeCodecInfo {
    pure comptime fn wire_width(self) -> usize;
}

struct FrameHeader {
    tag: u16,
}

impl CodecInfo for FrameHeader {
    fn wire_width(*self) -> usize {
        2usize
    }
}

comptime impl ComptimeCodecInfo for FrameHeader {
    pure comptime fn wire_width(self) -> usize {
        2usize
    }
}

test stage_dispatch_codec {
    let runtime_hdr = FrameHeader { tag: 7u16 }
    const STATIC_W: usize = comptime {
        let hdr = FrameHeader { tag: 7u16 }
        hdr.wire_width()
    }
    let _ = (runtime_hdr.wire_width(), STATIC_W);
}
```

In runtime code, `runtime_hdr.wire_width()` resolves to `CodecInfo.wire_width`. Inside `comptime { ... }`, `hdr.wire_width()` prioritizes visible `comptime trait` candidates and selects `ComptimeCodecInfo.wire_width`—with no `comptime_` method-name prefix.

## Standard Dual-Track `comptime trait`s (`Eq` / `ComptimeEq`)

The built-in and `meta` packages follow this exact pairing for everyday operations so users call the same method names in both stages:

- `builtin.Eq` / `meta.ComptimeEq`
- `builtin.Hash` / `meta.ComptimeHash`
- `OptionalOps` / `meta.ComptimeOptionalOps`

```flurry
struct TagId {
    raw: u32,
}

impl Eq for TagId {
    fn eq(*self, other: *Self) -> bool {
        self.raw.* == other.raw.*
    }
}

comptime impl ComptimeEq for TagId {
    pure comptime fn eq(self, other: Self) -> bool {
        self.raw == other.raw
    }
}

fn runtime_same(a: TagId, b: TagId) -> bool {
    a.eq(b.ref)
}

comptime fn comptime_same(a: TagId, b: TagId) -> bool {
    -- In comptime context, unqualified lookup prioritizes `comptime trait`
    -- (Tier 1), selecting `ComptimeEq.eq` without any `comptime_` prefix.
    a.eq(b)
}
```

Unqualified method lookup in a comptime expression checks visible `comptime trait` candidates first (Priority Tier 1) before ordinary traits (Tier 2):

- If exactly one `comptime trait` applies, it locks in; if it later fails signature or contract checking, lookup diagnoses that error directly rather than falling back to a runtime trait.
- If two `comptime trait`s compete, lookup reports ambiguity (disambiguate with `value.as(ComptimeEq).eq(other)`).
- Runtime expressions never consult `comptime trait` implementations.

## Custom Pattern Views (`case`) and Two-Phase Pattern Protocols

Flurry provides two complementary ways to customize pattern matching: lightweight **`case` views** on your own types, and **compiler-driven two-phase pattern view protocols** for syntax like `++`, `[a, ...rest]`, ranges, and virtual tagged handles.

### Custom `case` Views

A `case` view is declared inside a `struct` or `impl` block and returns an optional payload (conventionally `?Tuple<...>`): `null` signals non-match, while a present tuple supplies extracted values to `.name(p0, p1)` patterns. Annotating a read-only `*self` view with `^attrs.purity.p3` lets the pattern compiler cache one call across multiple arms and skip materializing wildcard (`_`) fields:

```flurry
struct HttpRequest {
    method: str,
    path: str,
    content_length: usize,

    ^attrs.purity.p3
    pub case post_json(*self) -> ?Tuple<str, usize> {
        if self.method.* == "POST" and self.content_length.* > 0usize {
            (self.path.*, self.content_length.*)
        } else {
            null
        }
    }
}

fn route(req: HttpRequest) -> str {
    req match {
        .post_json("/api/items", len) if len <= 4096usize => "create_item",
        .post_json("/api/items", _) => "payload_too_large",
        .post_json(path, _) => path,
        _ => "fallback",
    }
}
```

### Staged Compiler Pattern Protocols

Built-in pattern syntax connects to paired runtime `trait` and `comptime trait` protocols in `builtin` (see [`library/builtin/protocols/patterns.fl`](../library/builtin/protocols/patterns.fl)):

- **`ConcatPatternView` / `ComptimeConcatPatternView`** (`"prefix" ++ rest` / `head ++ ".fl"`): `impl ConcatPatternView for str` powers runtime matching using `*self`, while `comptime impl ComptimeConcatPatternView for str` powers compile-time string splitting using value-reference `self`.
- **`ListPatternView` / `ComptimeListPatternView`** (`[first, second, ...rest]`): provides runtime `*self` and compile-time `self` hooks.
- **`RangePatternView` / `ComptimeRangePatternView`** (`lo..hi`, `lo..=hi`): checks `RangeEnd<Bound>` in runtime and `RangeEnd<BoundComptime>` in comptime.
- **`VariantPatternView` / `ComptimeVariantPatternView`** (and marker `unsafe trait StableVariantPatternView`): lets compact data-oriented handles (such as an arena `NodeIndex`) match `.tag(p0, p1)` or `.tag { field: pat }` without an AoS `enum` layout, with `assoc View: pure comptime fn(Symbol) -> Type` computing each tag's payload view type.

Each protocol has a corresponding `unsafe trait Stable*` subtrait certifying referential stability so the compiler can deduplicate observations into a single decision DAG and prove exhaustiveness on closed tag sets.

## Variadic and Property Collection Protocols

Variadic calls (`f(a, b, c)`) and extended property calls (`f { host: "localhost", port: 8080 }`) likewise pair runtime `trait`s with independent `comptime trait`s in `builtin`:

```flurry
-- Excerpt from `library/builtin/protocols/ops.fl`:
-- pub trait VariadicCollector {
--     assoc Tmp: pure comptime fn(Type) -> Type = |_s: Type| -> Type { void }
--     fn variadic_init() -> Tmp(S) where S;
--     fn variadic_collect(tmp: *Tmp(S), args: S) -> ... Self where S;
-- }
--
-- pub comptime trait ComptimeVariadicCollector {
--     comptime fn comptime_variadic_collect(args: S) -> Self where S;
-- }
--
-- pub trait ExtendedVariadicCollector {
--     assoc Tmp: for<Ps: Type> Type = |_ps: Type| -> Type { void }
--     fn extended_variadic_init() -> Tmp<Ps> where Ps;
--     fn extended_variadic_collect(tmp: *Tmp<Ps>, properties: Ps) -> &properties Self where Ps;
-- }
--
-- pub comptime trait ComptimeExtendedVariadicCollector {
--     comptime fn comptime_extended_variadic_collect(properties: Ps) -> Self where Ps;
-- }
```

In a runtime variadic call, the compiler initializes caller-side temporary storage with `variadic_init()` and passes the evaluated argument tuple `args: S` into `variadic_collect`. In a compile-time call—such as a `comptime fn` taking `...items: meta.List<Type>` or a `meta.Object` property collector—the compiler routes automatically to `ComptimeVariadicCollector` / `ComptimeExtendedVariadicCollector` with zero runtime staging overhead.

## Key Takeaways

- Trait declaration form (`trait` + `impl` vs. `comptime trait` + `comptime impl`) and function execution stage (`fn` vs. `comptime fn`) are orthogonal; methods inside `comptime impl` must explicitly write `comptime fn` (or `pure comptime fn`) and use pointer-free `self`.
- Pair an ordinary runtime `trait` with an independent `comptime trait` whenever types participate in both stages (`Eq`/`ComptimeEq`, `Hash`/`ComptimeHash`, `ConcatPatternView`/`ComptimeConcatPatternView`, `VariadicCollector`/`ComptimeVariadicCollector`); comptime lookup prioritizes `comptime trait` without `comptime_` method-name prefixes.
- Declare custom `case` views (annotated with `^attrs.purity.p3` when read-only and stable) for reusable destructuring patterns with cached observations and skipped wildcard fields.

---

**Navigation:** [← 23. Attributes, Structural Reflection, and Custom derive fn](23-attributes-reflection-and-custom-derivers.md) · [Tutorial Index](README.md) · [25. Typed Staged Code Construction with CMTT →](25-typed-code-construction-with-cmtt.md)

**Authoritative References:** [Comptime and Runtime Phases of Traits](../docs/comptime/the-comptime-phases-of-traits.md) · [Syntax Protocols and Capability Entry Points](../docs/traits/protocols.md) · [Pattern Matching](../docs/control-flow/pattern-matching/index.md) · [`library/builtin/protocols/patterns.fl`](../library/builtin/protocols/patterns.fl) · [`library/builtin/protocols/ops.fl`](../library/builtin/protocols/ops.fl)
